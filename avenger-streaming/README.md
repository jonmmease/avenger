# avenger-streaming

Queries over the events of a chart, which run frame by frame. Each query's result equals its batch plan over every event so far, after every frame.

An `EventLog` holds a chart's events in the order of arrival. It numbers them in the column `seq` from 1, so the order of the events is a column that queries read and that has no ties, and it is the table of events of a catalog. The log merges the small batches that frames append into larger ones, since a plan reads many small batches slowly.

`split` splits the plan of a query over the table of events: for each read of the events, the stateless stages over it and a front that reduces their rows, and the rest of the query over the fronts' outputs, which joins or unions the outputs of several fronts, such as the drags, the double clicks and the clicks that a selection of boxes reads, each from a `MATCH_RECOGNIZE`. The reads whose outputs are equal nodes of the plan, as the reads of one temporary table at several places, have one front, whose output the rest reads at each of them. The split reads only DataFusion's plans and the node of `MATCH_RECOGNIZE` of avenger-datafusion-transforms, so the crate needs no parser. The fronts are:

- An `AGGREGATE`, grouped or ungrouped, or a `DISTINCT`, which keeps DataFusion's accumulators of each group.
- An `ORDER BY ... LIMIT` whose last key is `seq`, which keeps the first rows of its order.
- A `MATCH_RECOGNIZE` ordered by `seq`, which keeps each partition's rows after its settled frontier, the first row whose match more rows can still change. Each frame, it evaluates the conditions of that tail, matches it again, and computes the measures of its matches: a match before the new frontier is final, and its measures stay, while the measures of the open matches change with each frame.

None needs a retraction, since events only grow and a final match never changes. A read of the events in a subquery of an expression that reads no row around it, as `(FROM events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target)` in the value of a variable, has its stages and its front in the subquery, and the rest reads the front's output there. A query of another shape, such as a join of the events themselves or a correlated subquery that reads them, does not split, as a query that reads a function whose value changes on its own, such as `CURRENT_TIMESTAMP()`.

`split` visits every read of the events and gives a `Reason` for each cause for which the query does not split. A reason holds a `Kind` with a stable name, as `window` or `order-without-limit`, the node of the plan that causes it, the name under which the plan scans the events at its read, and a message. `Kind::class` tells a shape whose result grows with every event (`Class::Grows`) from a shape that the fronts do not cover yet (`Class::Unsupported`), and `Kind::help` gives the correction. The reads under one node that ends their stages, as the two sides of a join, share one reason. A reason names the operator nearest to the read that is no front. Rows that the query reads at several places, as a chart of several marks reads its rows, have the kind `shared-input` when they come from the events before a front reduces them. A caller tells `split` what each placeholder of the plan holds, as a `Param`: a constant, which the plan that runs holds as a literal, so it can be the count of a `LIMIT`, a value that a run binds, a value that changes with the frames, or no scalar value, such as the state of a selection, which no front reads.

`hazards` gives the costs of a query that splits and that still grow with the session, or that each frame pays again, each a `Hazard` with a `HazardKind`, its read, its node, a message, and a help:

- `latest-missed`: the rest keeps the first rows of an order over the matches of a `MATCH_RECOGNIZE`, and the front keeps every match, because the query reads the matches at several places under orders or limits that differ, has a limit that is no literal, or reads the state of a selection or a subquery in the stages or order before the `LIMIT`. A read of the matches under no such order needs them all, so it gives no hazard.
- `match-per-frequent-event`: an event of a type that a pointer writes many times a second (`FREQUENT_TYPES`) can pass the stages and start a match.
- `match-never-settles`: such an event reaches the pattern, and a match can end in a repetition without a most of a variable whose condition is `TRUE`, so no row closes the match.
- `front-reads-variable`: the stages or the front read a value that changes with the frames, so each new value builds the front again from the log.
- `group-per-event`: an `AGGREGATE` or a `DISTINCT` front has `seq` as a group key.
- `rest-plans-each-frame`: over a front's table, the rest holds an operator that `reuse::single_use` names. The hazard holds the operator as the rest holds it, so a caller drops a shared input that its optimizer inlines.

The two rules of the frequent events evaluate each condition for a row of a frequent type with SQL's three values. For such a row, `type` is the type, and `button`, `key`, and `variable` are `NULL`, as a chart's log writes them, and every other column is unknown. The row passes the stages when no filter is false or `NULL` for it, and it starts a match when the condition of a variable of the first row of a match can be true. The rules are conservative: a condition on `mark_id` has the hazard, and a condition on `type` or `button` that a pointer move does not meet has none.

`Fronts` runs the fronts of one plan and leaves the rest of the plan to its caller, which runs it where it runs its other plans, as a `ChartGraph` of avenger-query-graph does for the charts of a document. `tables` are the tables that the rest reads, one for each front, and `rest` is the plan over them, with the plan's parameters as placeholders. `apply` passes the log's new events through the stages of each read once, updates each front with the rows that they keep, and returns the tables whose rows changed, so a caller runs the rest only then. The run of a front, its stages and its state, belongs to the log: the `Fronts` of the plans of one session over one log share the run of their equal fronts, which are the fronts of equal stages, of equal reductions, and of equal values of the parameters that they read. Such a run reads each event once for all its plans, and each plan has tables of its own, which take the rows of the run at the plan's `apply`. The log holds a run while a `Fronts` does. When the rest reads the matches of a `MATCH_RECOGNIZE` only under row-wise stages and an `ORDER BY ... LIMIT`, as a query of the latest drag does, its front keeps the first final rows of that order and its table holds the limit's rows, so the cost of a frame doesn't grow with the number of matches. The rest can read them at several places when the limits are equal, as the reads of one temporary table that holds the order and the limit are, and the plan can have other fronts.

`set_params` takes the values of the parameters that the fronts read, which `reads` names. The fronts hold no event until the first values: the first `set_params` builds each front and applies the log, so fronts built after events hold them, and `apply` changes no table before it. A front that reads a changed parameter, in its stages or in itself, rebuilds from the log, or takes the run of an equal front of the new value that another plan holds. `Fronts::new` takes what each placeholder holds, as `split` does, and a plan whose front reads the state of a selection doesn't split.

A plan that doesn't split is its own rest, its one table is the log's, and `mode` gives its reasons. `reads_events` tells whether a plan scans the table of a log. The fronts run with one partition, whatever the session's, so each reads the rows of a frame in their order. A plan of a front over at most a batch of rows, as its stages over the events of a frame, runs in the session of small plans: `small::small_state` gives a session one partition and takes from its physical optimizer the rules that pay only over many rows (`small::SKIPPED_RULES`), which cost such a plan more than the run of its operators. Such a plan also plans its physical plan once and runs it again at each frame: `reuse::Reusable` is a physical plan that one run uses at a time and that resets the state of its operators before each run, and its scans of the tables in memory that a frame fills are `reuse::LiveTable`s, which read the table's rows when they execute. `reuse::reusable` tells whether a plan can run again: a plan with a shared input, a pipe `IF`, or a recursive query of DataFusion cannot, and `reuse::single_use` names such an operator. `Fronts::fallbacks` returns the error of each plan whose reusable physical plan failed to build, which then plans at each run. A chart graph of avenger-query-graph reuses the physical plans of its small nodes with the same pieces. `chain::ChainPartitions` is a rule of the physical optimizer for a session of one partition: where DataFusion merges the partitions of a plan, as the branches of a `UNION ALL`, with a task for each, a `chain::ChainExec` reads one partition after another, so the plan runs where there is no Tokio runtime, as in a page. A table of a front holds its columns as a batch plan gives them: a column of string views holds no buffer that its rows do not read, and a column without a `NULL` has no validity buffer.

```rust
let log = EventLog::new(pointer_event_schema)?;
let catalog = MemoryCatalog::new().with_table(&["events"], log.table());
let plan = avenger_sql::analyze(&syntax, &catalog, &library, &options).plan.unwrap();

let mut fronts = Fronts::new(ctx, log.clone(), &plan, &|_| Param::Value)?;
let rest = fronts.rest().clone();
fronts.set_params(&params).await?;

// Each frame: the frame's events, without `seq`.
log.append(frame_events).await?;
if !fronts.apply().await?.is_empty() {
    // Run `rest`, which reads `fronts.tables()`.
}
```

A query that reads the clock, such as `CURRENT_TIMESTAMP()`, runs as its batch plan, which reads the time when it runs. It runs on frames with events only, so its result doesn't follow the clock between them.

A known difference: DataFusion's grouped `MIN` and `MAX` over `NaN` differ from its ungrouped ones, and the streaming front keeps the ungrouped accumulators, so a grouped `MIN` or `MAX` over `NaN` differs from the batch plan.

## Tests

`tests/split.rs` tests the fronts that `split` accepts and the reasons of the shapes that it rejects, `tests/hazards.rs` a query with each hazard and a query near it without one, `tests/fronts.rs` the tables of the fronts of one plan and the frames that change them, and `tests/log.rs` the log's numbering and merging. The tests of avenger-query-graph compare the charts of a graph over events with the batch plans' rows after every frame, over a corpus of queries.
