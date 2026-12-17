# Writing a component for Avenger SQL

A component can export several functions. The SQL declaration selects one export for a scalar or window, or one interface for an aggregate. Avenger checks the embedded WIT types when analyzing the project. The host invokes the selected export through the standard Component Model. It supplies no imports, filesystem, network or clocks. Start with synchronous, self-contained components and review dependencies before granting execution.

## Create a project

```sh
avenger wasm init --language rust component
```

Choose `c` or `cpp` to generate a CMake project. Read the generated README and build inside the `component` directory. Rust uses Cargo, wit-bindgen and wasm-component-ld. C and C++ use CMake, wit-bindgen, Conan and WASI SDK. Use WASI Virt when the linked component still imports WASI services. Check that the component works with those services denied.

Inspect the result with `avenger wasm check PATH`. Copy the final component to `functions/square.wasm` in the chart project and try the generated `usage.av.sql`. Commit the binary together with the source and dependency lock. Consumers need only Avenger.

## Map SQL to WIT

```wit
package example:math;
world functions {
    export square: func(x: list<f64>) -> result<list<f64>, string>;
}
```

```sql
CREATE FUNCTION square(x FLOAT64) RETURNS FLOAT64
LANGUAGE wasm AS FILE 'functions/square.wasm';
```

A varying argument is a list of values. A scalar processes batches and must return one result per row. A scalar without arguments receives the batch length as a `u32`. A window sees one whole partition in the order the SQL call specifies. A `NOT AGGREGATE` argument passes one value. The error arm returns a message to the host.

| SQL value | WIT value |
| --- | --- |
| BOOL | bool |
| INT64 | s64 |
| FLOAT64 | f64 |
| STRING | string |
| BYTES | list<u8> |
| DATE | s32 days since the Unix epoch |
| TIMESTAMP | s64 microseconds since the Unix epoch |
| NUMERIC, BIGNUMERIC | decimal string |
| ARRAY | list of element values |
| STRUCT | record in field order |

Use `option<T>` for a nullable value, including at nested positions. A null in a required position fails the call. Match record field names in order, using hyphens for SQL underscores. A struct result can also be a record of columns. Nullable floating-point columns can use a record with `values: list<f64>` and `validity: list<u8>`. An empty bitmap means every value is valid. Otherwise supply one byte per eight rows, rounded up. A set bit means valid, starting with the low bit of the first byte. Leave unused high bits zero. A window taking `ARRAY<FLOAT64>` can receive a `fixed-size-list-f64-column` record. Each row contributes one nonempty list of `width: u32` values. All lists have the same length. The `values: list<f64>` field concatenates the lists in partition order.

The [Rust UMAP example](../examples/quarto-umap) takes one feature vector per row and returns two columns. The [C Graphviz example](../examples/quarto-graphviz) passes lists of parent IDs. Both materialize the layout as a table so later selections can reuse it.

## Aggregate state

The [C++ example](../examples/quarto-transit/component/api.wit) uses one list of points per group. Its four functions have the following roles.

1. `initialize` takes a group count and returns that many states.
2. `update` receives the states, group offsets and grouped argument columns.
3. `merge` receives offsets and partial states. Each range includes the destination state.
4. `finalize` receives the states and returns one SQL value per group.

All phases return a WIT result with a string error. Use the same state type throughout. Offsets are a list of unsigned 32-bit integers with one more entry than the group count. The optional final constant is present on every phase. Design the merge to work with different partition counts. Store all persistent state in the return values because any phase may run in a different instance.

## Publish and open a graph

Use `--allow-wasm` for trusted CLI execution and `AVENGER_ALLOW_WASM=1` for the Quarto engine. JavaScript needs its own permission. When a live graph needs a component, the native publisher emits an ES module and compressed core Wasm assets under content hashes. Preserve the published directory structure. Serve the files directly from the same HTTP origin without redirects. Serve modules as JavaScript. Cores may use raw gzip or HTTP gzip. Use a worker CSP that restricts scripts and connections to the trusted origin and permits Wasm compilation.

A direct host can reuse the publication configuration. The runtime option `wasm` points to Avenger itself. The graph option `wasm` holds the authorized components for that graph.

```js
const { createRuntime } = await import(new URL(config.runtime, document.baseURI));
const runtime = await createRuntime(config);
const url = new URL(graphName, new URL(config.graphs, document.baseURI));
const graph = await runtime.openGraph(url, config.graphBindings?.[graphName] ??
  { javascript: config.javascript });
// Close these handles when the document no longer needs them.
graph.close();
runtime.close();
```

The worker imports trusted JavaScript and component adapters. It can reuse an idle component instance within its registration. Specify `OPTIONS (instance = 'fresh')` for code that retains incompatible global state. A worker timeout can affect all graphs on that worker. Components compiled with standard exception handling require browser support for that feature.
