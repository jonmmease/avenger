# avenger-chart-datafusion

The DataFusion side of avenger's charts, for hosts that run plans natively and in WebAssembly pages: the functions that build charts, and the codec of the logical plans that call them.

## Functions

`functions::MarkInstance` is the aggregate of one bound call of a mark function: its template, which holds the layer's encodings and options without a table, and the fields of the columns of its table. Its accumulator collects the rows of its group, sorts them by the keys of the call's `ORDER BY`, and builds the chart of the layer with the rows as its table. `functions::WidgetInstance` is the aggregate of one bound call of a widget function: its template, which holds the widget without the values of a fitted domain, and the field of its column. Its accumulator summarizes the column over the rows of its group, the least and the greatest value for a slider or a range slider and the distinct values for a radio group or a check box list, without nulls and in ascending order, and builds the chart of the widget, whose root is a widget leaf. `functions::CompositionInstance` is the aggregate of one bound call of a composition, which composes the charts of the rows of its group. A planner binds each call to one of them, so each holds its options and takes only data columns and the keys of its `ORDER BY`. `functions::Combine` gives the scalar compositions, `layer`, `hconcat`, and `vconcat`, as functions without state, and `functions::combine` composes the charts of each row for them.

Every chart that the aggregates build names GoogleSQL's syntaxes for its format patterns, `functions::FORMAT_SYNTAXES`.

## Codec

`codec::PlanCodec` writes and reads a logical plan that builds charts, for a host that sends a plan to where it runs, such as a page. DataFusion's messages hold the plan, and the codec adds what they do not know:

- A mark's aggregate travels as the bytes of its template and its fields, a widget's as the bytes of its template and the field of its column, and a composition's as the bytes of its options.
- A function, an extension node, or a table that holds no rows of a source, such as the work table of a recursion, of the host that planned the plan travels through that host's `codec::HostCodec`. A host node whose expressions can call any function, such as the keys of `GROUP ROWS`, gives them with `HostCodec::node_exprs`, and the codec writes them with the functions of the plan. A session holds its hosts as `codec::Hosts`, an extension of its configuration, so the session that writes a plan and the session that reads it find the same hosts.
- A scan travels as the position of its table in the tables that the codec holds.
- A scan of the log of a document's events travels as a mark of its own, without a position. `PlanCodec::with_events` gives the codec the table of the log: the writer's codec marks the scans of that table, and the reader's codec scans the table of the reader's log in their place.
- A limit whose count or offset is not a literal, as `LIMIT n` by a variable that a run binds, travels as a node of the codec's own, since DataFusion's message of a limit holds two numbers. The reader gets the limit back.

A function without state travels as its name, and decodes from the functions of the session that reads the plan. A plan holds the aggregates, and not the declarations that a front end such as avenger-sql binds to them when it simplifies a plan's expressions, unless the front end's host writes its declarations, as avenger-sql's does for a call that waits for a run to bind a variable.

`functions::variable_value` checks a value that a widget set against the type of its variable: a value of another type is no value of the variable, and no run casts one.

## Dependencies

The functions depend on DataFusion's sub-crates. The codec depends on datafusion-proto and on the `datafusion` crate, whose logical plans it writes. The tests run a plan of a lifted chart and a round trip of the codec natively and in a browser, and enable chrono's `wasmbind` in WebAssembly, since DataFusion's metrics read the clock when an operator starts and ends:

```bash
cargo test --release -p avenger-chart-datafusion
```

```bash
wasm-pack test --release --headless --chrome avenger-chart-datafusion
```

On macOS, the browser build compiles C code for wasm32 with Homebrew's LLVM, through `CC_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/clang` and `AR_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/llvm-ar`.
