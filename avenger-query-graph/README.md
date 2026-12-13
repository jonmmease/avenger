# avenger-query-graph

Caches intermediate results across parameterized DataFusion queries. Compile the unoptimized plans of a document, such as the charts of a dashboard, into one graph, then run it with values for its parameters and selections. Each run reuses the cached results whose dependencies did not change, and computes the rest.

```rust
use std::collections::BTreeMap;

use avenger_query_graph::{Inputs, Outcome, ResultStore, SourceOptions, StoreConfig};
use avenger_selection::SelectionState;
use datafusion::{common::ParamValues, prelude::SessionContext, scalar::ScalarValue};

#[tokio::main(flavor = "current_thread")]
async fn main() -> datafusion::common::Result<()> {
    let mut ctx = SessionContext::new();
    avenger_selection_datafusion::register(&mut ctx)?;
    ctx.sql(
        "CREATE TABLE flights AS SELECT * FROM (VALUES \
         ('AA', 2023, 5.0), ('DL', 2023, 40.0), ('AA', 2024, 12.0), ('UA', 2023, -3.0)) \
         AS v(carrier, year, delay)",
    )
    .await?
    .collect()
    .await?;

    let store = ResultStore::new(StoreConfig {
        budget: 512 << 20,
        max_result: 64 << 20,
    });
    store.set_source_options(
        "flights",
        SourceOptions {
            materialize: true,
            ttl: None,
        },
    );
    let sql = "SELECT carrier, count(*) AS n FROM flights \
               WHERE year = $year AND selected($brush) GROUP BY carrier";
    let plan = ctx.sql(sql).await?.into_unoptimized_plan();
    let graph = store.compile(&ctx.state(), vec![plan])?;

    let inputs = |year: i64| Inputs {
        params: ParamValues::from(vec![("year", ScalarValue::from(year))]),
        selections: BTreeMap::from([("brush".to_string(), SelectionState::default())]),
        focus: None,
    };
    // The first run computes the scan, the year filter, and the count.
    let first = graph.run(&inputs(2023)).await?;
    assert_eq!(first.batches[0].iter().map(|batch| batch.num_rows()).sum::<usize>(), 3);
    // Another year reruns the year filter and the count over the cached scan.
    graph.run(&inputs(2024)).await?;
    // The first year again is a cache hit for the count, which reads nothing below it.
    let again = graph.run(&inputs(2023)).await?;
    assert!(matches!(again.outcomes.last(), Some(Outcome::Hit(_))));
    Ok(())
}
```

## Contract

- Compile **unoptimized plans** with **unbound placeholders**, such as `DataFrame::into_unoptimized_plan` gives. A selection's state is a placeholder in a `selected` call of avenger-selection-datafusion.
- `Run::batches[i]` holds the result of the `i`th plan that `compile` took.
- A run spawns its computations, so it must run inside a Tokio runtime.
- `StoreConfig::budget` and `StoreConfig::max_result` bound the bytes of cached results, not the memory of the computations in progress.
- `SourceOptions::materialize` applies to the graphs that the store compiles after it changes. `SourceOptions::ttl` applies at the next run of every graph.

## How results are reused

The graph cuts each plan into nodes where its dependencies change (see [Where a plan is cut](#where-a-plan-is-cut)). A node's cache key holds its subplan, the providers of the tables that it scans and their versions, the values of the parameters that it reads, the selection clauses that it reads, and the session's settings. A node reads only the clauses of the owners that its `selected` calls keep, as `avenger_selection_datafusion::selection_reads` reports them. Moving a brush therefore keeps the cached results of the nodes that skip that brush's owner, such as the brushed plot's own cross filter.

A node caches only the columns that the nodes above it read. A run learns them from the bound, optimized plans of those nodes. When a cached result lacks a column that a new reader needs, the node is computed again with both sets of columns.

The store keeps cached results within `budget` and evicts the least recently used. A result larger than `max_result` or than `budget` is used by its run and not cached. Identical cacheable subplans that are cut into nodes, such as a CTE with two references, share one result.

## Prepared plans

A node keeps its plan after DataFusion's analyzer and optimizer: its prepared plan. A value of a parameter is a placeholder in the prepared plan, and each run binds its values before it makes the physical plan. A new value of a parameter, such as each step of a slider, therefore computes the node again without the analyzer and the optimizer.

A prepared plan is for the columns that the node's readers need, the clauses of the selections that the node's own operators read, and the type of each value. A node keeps its 8 prepared plans of the latest use. The optimizer does not see a value that a run binds after it, so a prepared plan is the plan for every value. The optimizer therefore removes no input that a value hides, such as the input below a condition that is false for the value, and the node of that input computes.

A value in a call of an aggregate function or of a window function that rewrites its call in the optimizer, one with a `simplify`, is the exception. Such a function can need its arguments as literals there, as the aggregate of a chart's mark does. So a run binds the value before the optimizer, and the node prepares a plan for each such value.

A limit or an offset by a value is not a literal in a prepared plan, such as the cast of a value. A run evaluates it after it binds its values, because DataFusion's physical planner takes only a literal there.

A call of a session-clock function (`now()`, `current_timestamp()`, `current_date()`, `today()`, or `current_time()`) in a prepared plan is a placeholder too, which a run binds to the value for its start time. A node that calls another stable function prepares no plan: each run binds its values and then optimizes its plan.

When the plan of a node fails to prepare, as the plan of a function that takes only a literal does, the run binds the node's values and then optimizes its plan. If that plan does not fail, the node prepares no more plans, and `QueryGraph::fallbacks` reports the error. If that plan fails too, the run fails with its error, and the next run prepares the node's plan again. A node that prepares no plan has the same rows and the same cache key as one that does. An error of a prepared plan after the optimizer, in the physical planner or in an operator, is the error of the run, except in a reused plan.

A node whose scans are all in memory also keeps the physical plan of its prepared plan: a reused plan. When the node reads at most one batch of rows (`small`), it plans with one partition and the light optimizer (`small_state`); when it reads more rows, it plans with the session's `target_partitions` and every physical optimizer rule except dynamic-filter pushdown (`reusable_state`), keeping both tiers separately keyed so crossing `batch_size` reuses each tier without collision. A reused plan reads each value of a run from a cell, through a call of a function that returns the cell's value, the result of each input from a slot that the run fills, and each table in memory when it executes. A run writes its values and its inputs, resets the plan's operators, and executes it, so a new value, a new result of an input, or new rows of a table in memory plan nothing. A reused plan holds the values of the limits and the offsets as literals, and the order of each input's result, so a new value of a limit or a new order of an input builds a reused plan for it. A prepared plan keeps its 8 reused plans of the latest use.

A node plans at each run when it scans a table that is not in memory, and when its plan holds a pipe `IF`, whose branch the query planner chooses, or a recursive query of DataFusion. Shared inputs (`SharedExec`) and avenger's own recursion reuse their physical plans, keyed by the values of any parameterized `WITH DEPTH` bounds. It also plans when another run executes its reused plan at the same time, since a reused plan holds the values of one run.

When a reused plan fails to build or to execute, the run binds its values and plans them. If that plan does not fail, that prepared entry reuses no more plans (while other entries of the same node continue reusing theirs), and `QueryGraph::fallbacks` reports the error, as the plan of a function that takes only a literal argument, such as the offset of `lag`, does. If that plan fails too, the run fails with its error, and the entry goes on reusing its plans.

## One partition for small inputs

A node that reads at most the rows of one batch of the session (`datafusion.execution.batch_size`, 8,192 by default) computes with one partition. The rows that a node reads are those of its inputs and those of the tables in memory (`MemTable`) that it scans, such as the tables that the fronts of a query over the events fill. The partitions of the session cost such a node more than they give it: each adds operators that repartition and merge a few rows. A node that reads more rows computes with the partitions of the session, and so does a node that scans a table that is not in memory, since nothing counts the rows of that table before the scan. The limit counts the rows that a node reads, and not the rows that it makes.

The result of a node that computes with one partition is in the order of its rows, and a node that reads it reads it in that order. So the rows of a query without an `ORDER BY` can come in another order than the session's partitions give them. A query that needs an order states it, as in any session. A floating-point aggregate of such a node can also differ in its rounding from the aggregate that several partitions compute and merge.

Such a node is a small plan, and it also plans without the rules of DataFusion's physical optimizer that pay only over many rows or many partitions: those that move a projection, a filter, a limit, or a sort towards the sources, answer an aggregate from the statistics of a source, or change how many rows an operator keeps or buffers (`SKIPPED_RULES` of `avenger_streaming::small`). DataFusion plans each computation of a node physically, and those rules cost a node of a few rows more than the run of its operators. The node keeps the rules that add the sorts and the merges that its operators require, and every rule of the session that is not DataFusion's. Its rows are the same with and without the skipped rules, except that a `LIMIT` over rows that tie in its order can keep other rows of the tie. A node of a baked graph, which has one partition at any size, plans as a small plan under the same limit of rows.

## Sources and Task integration

`ResultStore::set_source_options` sets two options for a table:

- `materialize`: each scan of the table is a node, so later runs can reuse the scan's cached result instead of reading the table again. This suits files that a scan parses on every read, such as CSV.
- `ttl`: the minimum interval between checks of the source. When several names of one provider set one, the shortest applies. A listing table gets a new version when the paths, sizes, modification times, or entity tags of its files change, and at its first check. A table of another kind gets a new version at each check. The default is `ttl: None`, and a provider is unchecked only when none of its known names sets a time to live.

A new version removes the cached results of the old one from the store at once, and a result that was computing when its source changed is not cached. A run checks each expired source that it reads before it computes any key. `ResultStore::revalidate` checks every expired source, and returns whether any source has a new version. `ResultStore::table_changed` gives a table a new version after a known change inside it, such as an `INSERT INTO` a `MemTable`. Each provider has one version and its own checks, so two sessions can register different tables under one name, and a change through any name of a provider reaches every graph that reads it.

An app runs the graph in an avenger-app `Task` whose request key is `QueryGraph::key`. The key identifies the inputs that the plans read and the focus, so the task ignores a gesture that changes nothing that the plans read. `key` checks no source, so a host that reloads on an interval calls `revalidate` and requests a run when it returns true.

## Concurrency and cancellation

Independent nodes, such as the branches of a `UNION ALL`, compute at the same time. Concurrent runs with the same node key share its computation when it computes the columns that they need, and a run that needs another column starts a wider one. A computation that fails or panics leaves the store, so the next run computes the node again. A computation holds the computations whose results it reads. When a newer request replaces a run, the computations that nothing else waits for continue until the next run of the same graph has computed its keys. That run takes over each computation that it needs, and stops the others.

## Reloading a document

To reload a document, such as after an edit of its chart specification, compile its new plans with the same store and the same session. The store keys results by their content and not by their graph, so each node of the new graph that equals an old node hits the old node's result, and a new run joins the old graph's computations of equal nodes. A new graph also cuts its plans at each subplan whose result the store keeps or computes, so an edit above a kept aggregate, such as a new encoding or order, reuses the aggregate. Compile and run the new graph before you drop the old one: dropping a graph's last clone stops its computations that nothing waits for, and a computation that a new run joined continues.

A node's identity holds its plan's aliases, qualifiers, and column order, and the providers of its tables, compared by address. Reuse therefore needs plans that a reload builds the same way, and tables that the reload does not register again.

## Pre-aggregation

A run's inputs can name a `Focus`: the selection that is about to move. The run then prepares the plans with avenger-selection-datafusion's `preaggregate::prepare`, so each eligible aggregate that the selection filters becomes a rollup over a cells subplan, which does not read the moving clause. Which aggregates are eligible is described in [the selection crate's README](../avenger-selection-datafusion/README.md#which-plans-qualify). When the cells are a node of their own, a run with a focus computes them even when its rollups are cache hits, and a move recomputes the rollups over the cached cells while the store keeps them.

Cells inside a subquery expression are not a node of their own, so no run keeps them, and the graph runs such a focus with the direct plans, which cost less than cells that compute again at each move. Cells that are larger than the store keeps, and cells that the store evicts for its budget, compute again at the next move that reads them.

The focus changes how a run computes its results while it preserves the query's semantics. A node that holds a rollup has the cache key of its counterpart in the direct plans, so a result that one focus computed serves a run with another focus or without one. When `Focus::serves` rejects the selection's state, such as a brush of another grid, the run uses the direct plans. Floating-point aggregates of a rollup can differ from the direct plan's in their rounding.

## A document's charts

`ChartGraph` runs the plans of one document's charts as one graph: `run` takes the clauses of the document's selections and the values of the variables that its widgets set, each by its name, and returns each chart's rows. `ChartGraph::new` compiles the plans over their sources with `ResultStore::compile`, with the values of their parameters and the document's selections, and its graph is live.

`ChartGraph::with_variables` gives a live graph the variables that the document's widgets set and the values that the document computes from them:

- A `ChartVariable` is a variable that a widget sets: its name, the placeholder by which the plans read it, and its first value, which gives its type. A run takes its value by its name, as it takes the clauses of a selection. A variable that a run does not name has its first value. So has a variable whose value is of another type than the variable: `avenger_chart_datafusion::functions::variable_value` checks the type, no run casts a value, and the run does not fail.
- A `ChartValue` is a value that the document computes from its variables, as the `SET` of a script variable does: the name of the variable that takes it, its placeholder, and its plan, of one row and one column. A run computes the values in their order, each on a graph of its own in the graph's store, and binds each for the values and the charts after it, so a value is computed again only when a variable that it reads changes.

`ChartGraph::reads` names the selections and `ChartGraph::variable_reads` the variables that the charts read, directly or through a value, so a host runs the graph when one of them changes.

A `ChartValue` with a `ChartSchedule` is the value of a statement on a schedule, as a `SET` of avenger-sql with `OPTIONS (every = ...)` is: the position of its statement among the document's statements on a schedule, its `Period`, a number of milliseconds, each frame of the host, or the plan of an expression of milliseconds, the plan `enabled` of its condition, whether it is `immediate`, and the value of its variable before the first run. The graph holds the value between the runs of the statement, and the plan reads it by the value's own placeholder, so a counter reads its count.

- The first tick of a graph, which its first run is when no tick came before, runs each statement of each frame and each statement with `immediate`. A statement with a period of milliseconds and without `immediate` first runs when its first period ends. `ChartGraph::tick` takes the time of a tick, on a clock of the host that does not go back, and runs the statements that are due at that time, in the order of the values: each statement of each frame, since each tick is a frame of the host, and each statement whose period of milliseconds ended. It tells whether one gave its variable another value, so the host runs the graph only then.
- The period of a statement without a condition starts at the first tick of the graph. The statement is due when the time of a tick reaches the start of its period plus the period, and its next period starts at the time where the run was due, so a tick that comes late does not delay the runs after it. A tick later than a whole period runs the statement once, and a period shorter than a frame gives a run at each tick. A tick where no statement is due does nothing, and is no tick of the graph. A run computes no value on a schedule at another time, so a value that reads the time, a chance, or the events stays between its ticks.
- A tick computes the options of a statement when it reaches the statement, in the order of the values, so an option reads the new values and rows of the statements above it. It computes `enabled` at each tick. While the condition is not true, the statement does not run, the graph holds no period of it, and the statement gets no event of `NewEvents` that arrived. In the tick where the condition turns true, the period of the statement starts, a statement with `immediate` runs, and the place of the statement in the log is where the latest tick ended.
- A tick computes a `Period` of a plan when a period starts: in the tick that enables the statement, and after each run, with the values of that run. The period keeps that length until it ends. A length of zero or less ends the tick with an error, and after a run the run stands. A null starts no period, and each tick computes the plan again until it gives a number.
- The plans of the options are values of the graph that no chart reads: a baked graph holds them with the value of its statement, and the file names them by their positions among its values.
- The values of one statement of several variables stand side by side with one position. A tick computes each from the values before it, and then holds them all.
- A statement reads the values of its tick: the variables of the widgets, the values that the graph holds, and the values without a schedule before it, which the tick computes. A statement that reads the events reads what its fronts keep of the events so far, so a host pushes the frames that it holds before a tick.
- `ChartGraph::next_tick` tells a host when the graph next wants a tick, as a `NextTick`: at each frame of the host, for a graph with a statement of each frame, a statement with a condition, or a period that waits for a number, or at the time where the earliest period ends, which is at once before the first tick. A host keeps no timer of its own for a period, and asks again after each tick. `ChartGraph::scheduled_values` gives the values that the graph holds, by the names of their variables. `ChartGraph::scheduled` gives a `Scheduled`, the values and the rows of the tables below, each with whether a tick found its statement enabled, the start of the period of its statement, and the length of a period that a plan gave, and `ChartGraph::set_scheduled` gives a new graph those of the graph before it, as a window does after a reload of its script. The start of the new graph then runs the statements of each frame from them, a statement that was enabled does not run again for its `immediate`, and each period goes on from its start.
- A baked graph holds each value on a schedule with its plan, whatever the plan reads, its period, and its value before the first run, and so does the file. The bake runs no statement on a schedule: the first rows of the charts are those of the values before the first run, and the graph of the file starts as a live graph does.
- A chart or a value without a schedule that calls the time or a chance, and reads nothing that a run binds, keeps the rows of the bake in a baked graph. A live graph computes it at each run.
- With `ChartSchedule::events`, a new value of the variable is a row of the graph's log of events, as a `SET` of avenger-sql with `events = TRUE` asks: a row of `avenger_chart::events` of the type `set`, with the name of the variable, the value as text, and the time of the tick. The graph appends the rows of a tick as one frame, through the step of a push, after the statements of the tick ran, and only while a plan of the graph reads the events. So no statement of a tick reads a row of that tick, a statement that reads its own rows reads them at its next tick, and a tick whose value is the same adds no row. The row of the start is in the log before the first run reads it. The file of a baked graph holds the flag.

`ChartGraph::with_tables` gives a live graph the tables on a schedule of the document, as a `CREATE TABLE` of avenger-sql with `OPTIONS (every = ...)` is. A `ChartTable` is the name of a table, its `TableRows`, the plan of its statement, the position of the statement among the statements on a schedule, its `Period`, the plan `enabled` of its condition, whether it is `immediate`, and the number of the graph's values that stand before the statement. An option of a table reads the rows of now of its own table.

- A `TableRows` holds two tables of the columns of the statement: the rows of now, and the rows that the table held when the latest tick began. The plans of the charts, of the values, and of the tables scan them, so a host builds the plans over `TableRows::now` and `TableRows::previous` before it builds the graph. Both tables have no row before the first run.
- A tick first keeps the rows of each table as the rows of before, and the value of each variable on a schedule under the placeholder `ChartSchedule::previous` of its value. It then runs the statements that are due in their order, the tables among the values: a run of a table's plan gives the table its rows of now. The store's version of a table moves when its rows do, so the next run computes what reads the table and nothing else.
- `ChartGraph::tick` tells whether a run of the charts can give other rows: a statement changed a value or the rows of a table, or a plan without a schedule reads rows or values of before the tick that the tick changed. A table steps at its ticks only, and a run of the charts between two ticks reads the rows that the table holds.
- A statement that fails ends its tick with its error: its table keeps its rows, the statements after it do not run, and the statements before it keep their new values and rows.
- A `NewEvents` is the events since the last tick of one statement, over the graph's log: a table of the columns of the log's table, which the plan of the statement scans, and which the graph fills before each run of the statement with the events that no run of it has read. `ChartTable::new_events` and `ChartSchedule::new_events` hold it for a table and for a value. The first run reads every event so far.
- A table of other columns than the rows of a `Scheduled` starts without a row, and its statement reads every event so far. Each statement keeps its place in the log with its values or its rows.
- Timed tables start empty in both the baked graph and the file. Baking never fires a timer.
- A `Period::OnChange` table runs at bake time. If the table depends on a changing input, the graph file includes its initial rows as an Arrow IPC stream. A brush or widget that the table does not read leaves those rows in place. Each decoded graph has its own providers. Older files without initial rows recompute them on first use. If a plan cannot travel, `ChartGraph::encode` warns and the reader keeps the initial rows.

`ChartGraph::new` also takes the log of the events of the document's charts, an `EventLog` of avenger-streaming. A plan of a chart or of a value that scans the log's table runs through the `Fronts` of that crate: the graph holds the fronts of the plan, which reduce the events of each frame, and compiles the rest of the plan, which reads the tables of the fronts. So a frame costs a plan its new events, and not every event so far. The plans of a graph that hold equal fronts, as the plans of the values and of the charts that read one temporary table over the events, share the run of that front: the events of a frame pass through its stages once, and each plan has a table of its own with the rows of the run.

- `ChartGraph::push` appends the events of a frame to the log, applies them to the fronts of each plan, and tells whether a table that a plan reads changed, so a host runs the graph only then. The store's version of a changed table moves, so the next run computes the nodes above it and no other. `ChartGraph::push_frames` appends several frames in their order and applies them to the fronts once, with the result of a push of each one, so a host that holds the frames of several inputs gives them together. When the log refuses a frame, the frames before it apply, the frames after it do not, and the call returns the error.
- A run gives the fronts of each plan the values of the parameters that the fronts read, before the plan runs: a variable, or a value that the run computed. A front that reads a changed value rebuilds from the log, or takes the run of another plan's equal front of that value. `ChartGraph::variable_reads` holds the variables that the fronts read.
- The step of a push and the step that gives the fronts their values run one at a time and each to its end, also when its caller drops, so a run and a push that overlap leave no result of the rows before them. A run whose values a later run replaced can return the rows of the later values, so a host keeps the rows of its latest run.
- A plan that doesn't split runs over the log after each frame, as its batch plan. `ChartGraph::batch_plans` gives each as a `BatchPlan`: its owner and the reasons of avenger-streaming's `split`, such as a read of the clock or a front that reads the state of a selection. A test of a host can assert that it is empty.
- An event that a front fails on is an error of each run after it. The push that held the event tells that a table changed.
- A plan splits as its script wrote it, before its subqueries become joins, so a read of the events in a subquery of an expression has its front in the subquery.
- `ChartGraph::reads_events` tells whether a plan of the graph reads the log. A baked graph and the graph of a file take the frames of a host as a live graph does, into a log of their own.

`run` also takes a focus: avenger-selection's `Focus`, the selection that is about to move, by its name, as the clauses are by name. The graph runs its charts' plans with the focus of [Pre-aggregation](#pre-aggregation), and gives the ranges of the focused owner their cells with `Focus::with_cells`, so a host that got its clauses without their cells, as from a change message of the chart format, passes them as they are. A range with cells selects the rows of its cells, and a range without them the rows between its ends, which can differ for a row on the far edge of the box. So a host that passes a focus keeps each clause with the cells that `Focus::with_cells` gives it, and its later runs without the focus select the same rows. A focus of a selection that the document does not have, a focus that the clauses of its owner do not fit, and a focus whose cells the store does not keep run the plans as they are. A live graph, a baked graph, and the graph of a file take a focus alike. The module exports `Focus` and `FocusDimension`, so a host names one crate.

`ChartGraph::bake` gives a graph that reads no source, which follows a reader's selections and widgets where the sources are not, such as a page, without a server. The bake compiles the plans of the charts and of the values again with every scan as a node of its own, and runs them for empty selections and the first values of the variables. The baked graph holds:

- A table for each node that reads no selection, no variable, and no event, and that a plan scans. A table holds the columns that the plans read for any state of the selections and any value of the variables, and the columns that each selection's tools test, which a `ChartSelection` names. The bake finds those columns in plans that it optimizes with the variables unbound, so the first value of a variable folds no column away, and it keeps the first column of each node that reads a selection or a variable, which a reader of the node's rows reads. It holds every column of its node when a selection's columns are unknown. The scans of one table are one node, whatever name each query gives its scan, since a node that is a scan alone is the scan of its provider. So the charts of a document that read one table share one table of the graph, with the columns that any of them reads.
- For each chart that reads a selection, a variable, a value, or the events, its plan above those tables, with the values of its parameters. The placeholders of the variables and of the values stay in the plan.
- For each chart, its rows for the first state. A chart that reads no selection and no variable has only these.
- Each variable with its first value, and each value with its first value and, when it reads a variable or the events, its plan above the tables.
- For a graph whose plans read the events, a log of its own, without an event. The bake reads no row of the live graph's log, so the first state of a baked graph is the state before the first event, and the events before the bake are not in it. A scan of the log stays in each plan that reads it, and the baked graph splits the plan into its fronts and its rest as a live graph does, with the plan's subqueries as joins. `push` appends a frame to the log of the baked graph.

A baked graph compiles its plans with `ResultStore::compile` on a store of its own, with its tables as their sources, in the session that the bake takes, and puts each chart's rows and each value for the first state into the store, so the first run computes nothing. Its runs go through `QueryGraph::run`, so a baked graph binds, plans, keeps, and shares results as a live graph does. A chart whose plan calls a volatile or a stable function runs at each run, since no store keeps its result. A state that tests a column that the graph's tables do not hold fails with an error that names the column, since a baked graph has no source to read it from.

`ChartGraph::encode` writes a baked graph as a file, and `ChartGraph::decode` reads the file as a baked graph. A plan travels through avenger-chart-datafusion's codec, so it holds the aggregates of its charts, or the declarations that a host of the session writes, as avenger-sql's host writes the call of a mark that waits for a run to bind a variable. The encoder checks each plan in the graph's session: the plan decodes, optimizes, and plans there, with the first values of the variables. DataFusion's message of a plan does not hold every plan that runs, and a graph and the codec close each gap that a query can reach. The message holds no `IN` subquery, no `EXISTS`, no comparison with `ANY` or `ALL`, and no reference of a subquery to the query outside it. So a graph holds the subqueries of its plans as joins, by the rules of DataFusion's optimizer that rewrite them when a plan runs, before it cuts the plans: the live graph, the baked graph, and the file run one plan, and the subquery is a node whose rows a run keeps. The message holds only a literal limit and a literal offset, so the codec writes a `LIMIT` or an `OFFSET` by an expression, such as a variable, as a node of its own. A plan that fails the check, or that does not encode, does not travel, such as one that reads a variable of its session, as `@name`, in a term of a filter with its selection. Its chart keeps its rows for the first state, and `Encoded::warnings` names it, with what it reads. A value whose plan does not travel keeps its first value, with a warning too. A file of a graph that reads the events holds the schema of an event, and `decode` makes a log without an event, which takes the frames that the reader's host pushes. A node of `MATCH_RECOGNIZE` travels as its call, so the reader's plan splits at it as the writer's does.

A file has four layers, each in the format of the code that reads it:

- The file's messages, which hold the rest. They are the messages of package `avenger.graph.v1`, which `proto/avenger/graph/v1/graph.proto` defines and documents, and which the `proto` module exports as prost types: `ChartGraphFile`, with a `TableFile` for each table, a `ChartFile` for each chart, a `SelectionFile` for each selection, a `VariableFile` for each variable, and a `ValueFile` for each value. The file records its own version, which `ChartGraphFile::from_bytes` checks, and the version of DataFusion whose messages it holds.
- The rows of a table and of a chart, each an Arrow IPC stream in a `ResultFile`, and the first value of a variable and of a value, each an Arrow IPC stream of one column and one row.
- The plan of a chart or of a value, an encoded `datafusion.LogicalPlanNode`, which is DataFusion's message of a logical plan. A schema is DataFusion's message too, an encoded `datafusion_common.Schema`.
- The payloads inside a plan: what avenger-chart-datafusion's codec writes for a scan of one of the file's tables, for a scan of the log of the events, for the state of a function, and for a node of a host. The codec and its hosts define these bytes.

The crate builds for WebAssembly, where a run spawns its computations on the page's event loop.

## Inspecting a graph

`QueryGraph::nodes` returns the nodes of the direct plans, or of the variant for a focus. Each node has its plan, with the scan of each node that it reads named `input_<position>`, the inputs that its own operators read, and the nodes that it reads. `Run::outcomes` tells, for each node, whether the run hit its cached result, computed it, computed it without caching it, or did not read it, with its rows, bytes, columns, and time. `QueryGraph::to_dot` and `Run::to_dot` write the same as Graphviz DOT graphs. `QueryGraph::fallbacks` returns the error of each node that stopped preparing its plan or reusing its physical plan (see [Prepared plans](#prepared-plans)). `ChartGraph::fallbacks` returns those of the graph of its charts and of the graph of each value. A test of a host can assert that it is empty.

## Where a plan is cut

A cut goes below each operator that reads an input that the operators below it do not read: a parameter, the clauses of a selection's owners, or a call of a volatile or stable function, such as `random()` or `now()`. Everything below the cut is one node whose result serves every value of that input. A filter's conjunction is first split into a stack of filters, ordered by the number of inputs that each conjunct reads, so `WHERE year = $year AND selected($brush)` makes the year filter a node, and a brush move reruns only the node above it.

Some subplans are never cut:

- A subplan that calls a volatile or stable function stays with the operator that reads it, and its node is computed on every run.
- Inside a recursive query, of DataFusion or of avenger-datafusion-recursive, and inside a subquery expression, only a table scan is cut. The term of a recursion reads the work table that its execution fills, so no subplan that holds the scan of the work table is a node, and the work table is no source. A subquery's other operators can read the columns of the query outside it.
- The branches of an `IF` of avenger-datafusion-if are cut as the term of a recursion is: they read the leaf that the choice of a branch fills with the rows of the input, and only the chosen branch runs. Its input and its selector are cut as any input is, so a new value of a variable chooses again over the kept rows of the input. The leaf is no source, and a node that scans only a leaf computes with one partition when it is small.
- The subqueries of `GROUP ROWS` of avenger-datafusion-group-rows are cut as the term of a recursion is: they read the leaves that the node fills with the rows and the keys of each group. Its input is cut as any input is. The leaves are no sources.
- A table scan is a node of its own only when its source's scans are materialized, as every scan of a graph that bakes is, inside a subquery expression and a recursive query too, so the extent of a `bin` over the rows of a selection reads a node, not a file.

Each node is bound and optimized apart from the others, so a filter that reads an input never moves through a cut. A cut that the optimizer removes, such as one below a filter that is false, does not run. The optimizer removes a cut only for a value that it sees (see [Prepared plans](#prepared-plans)): the node below `LIMIT $rows` runs when the value of `$rows` is 0, and the node below `WHERE $shown` runs when the value of `$shown` is false. A cached result keeps the order of its rows, so a sort below a cut and a limit above it select the same rows as the plan without the cut.

## Script tables and views

Each graph shares a table result across readers. A table without a timer runs on its first pass. It runs again when its parameters, selections or scanned providers change. It publishes new rows before advancing its provider version. The graph keeps the rows outside the result cache, so eviction cannot redraw a random value. A timed table also retains its previous rows.

Baking computes static tables and saves the columns that surviving plans use. A live table travels as a plan. The graph evaluates tables in statement order among the computed values. A view expands into its readers and lets filters reach the underlying sources.

## Automatic preaggregation

A single SQL selection writer or a widget can move an exact filter without a pixel grid. The chart graph compares the writer's effective clause with the last accepted render. A widget can instead send its target with its change. A missing hint leaves ordinary queries usable. The hint never changes a selection or goes into a baked graph.

The first move runs directly. A second move with the same source and stationary filters can build aggregate states by observed value and reader group. The graph samples at most 16,384 rows already in memory and estimates build size separately using the full row count. Small tables, nearly unique pairs, variable-width states and unsupported plans stay direct. If a speculative build fails, only the reader retries. A change to a stationary filter or source starts a new decision.

A fixed numeric slider that sets a variable can use comparison buckets when one SQL writer reads that variable as a single range bound. For example, a slider setting `minimum` in `SET picked = IF(minimum > 0, score >= minimum, NULL)` uses inclusive lower bounds. The writer determines the comparison. The graph checks the bound projection without evaluating it, so a false guard still skips its operand. Arithmetic, multiple possible writers and range variables can still use observed values.
