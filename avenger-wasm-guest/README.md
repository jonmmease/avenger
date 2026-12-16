# Write an Avenger function in Rust

For C, see the [header and examples](C.md).

Build a `cdylib` for `wasm32-unknown-unknown`. Start with
[nullable squares](fixtures/square/src/lib.rs), [sum of squares](fixtures/squares/src/lib.rs)
or [a partition of lists](fixtures/partition/src/lib.rs). The macro supplies
the [ABI 0](../avenger-wasm-abi/README.md) exports and signature. Use
`avenger_wasm_guest::arrow` for the SDK's version of Arrow.

From the checkout root with Rust 1.96.0 and its wasm32 target installed,
rebuild the committed fixtures with these commands.

```sh
for name in square squares partition borrow; do
  dir="avenger-wasm-guest/fixtures/$name"
  cargo build --release --locked --target wasm32-unknown-unknown --manifest-path "$dir/Cargo.toml" --target-dir target/guests
  cp "target/guests/wasm32-unknown-unknown/release/$name.wasm" "$dir/"
done
CLANG=/opt/homebrew/opt/llvm/bin/clang bash avenger-wasm-guest/fixtures/c/build.sh
```

The fixtures share an independent lockfile. Each supplies the memory maximum at
link time in `build.rs`. The C example uses LLVM Clang 21, Rust's wasm-ld
and Python 3. It initializes once and accepts a single request of up to
1 MiB. Choose a larger arena for larger batches.

## Several functions in one module

The standalone attributes publish a single entry called `default`. To share a
library across functions, put their definitions inside `avenger_wasm_guest::module!`.
Scalar and window entries use the Rust function name unless you specify
`name`. Give each aggregate implementation a name explicitly. Declare state
types and helper functions outside the macro. See the [combined fixture](fixtures/squares/src/lib.rs).

```rust
use avenger_wasm_guest::{arrow::Float64Array, Result};

avenger_wasm_guest::module! {
    #[scalar]
    fn square(x: &Float64Array) -> Result<Float64Array> {
        Ok(x.iter().map(|v| v.map(|n| n * n)).collect())
    }

    #[window]
    fn reverse(x: &Float64Array) -> Result<Float64Array> {
        Ok(x.iter().rev().collect())
    }
}
```

```sql
CREATE FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm
OPTIONS (entry_point = 'square') AS FILE 'math.wasm';
CREATE FUNCTION backwards(x FLOAT64) OVER w RETURNS FLOAT64 LANGUAGE wasm
OPTIONS (entry_point = 'reverse') AS FILE 'math.wasm';
```

Omitting `entry_point` selects `default`. To provide that entry alongside
others, use `name = "default"`. A `single_call` annotation on any entry
applies to the whole module. Keep results independent of instance reuse.

## Function signatures

A scalar function takes borrowed arrays and returns one array of the
same length in `avenger_wasm_guest::Result`. For a zero-argument function, take
a `Batch` argument first and use `rows`. A window sees a whole partition.
Represent a constant by `Option<i64>`, `Option<f64>`, `Option<bool>` or
`Option<String>`. Give list, struct and decimal arguments an explicit
`input` schema and supply `output` for complex results. Write all parameters
in order and mark constants `NOT AGGREGATE`. A conflicting Rust type,
a missing nested schema or a duplicate entry name fails compilation.
Use `StringArray` for UTF-8 and microsecond timestamps with UTC timezone.

For an aggregate, use the `aggregate` attribute on an `impl Aggregate`.
The input can be a tuple of array references. For a trailing constant,
declare `type Options = Option<i64>`, for example, and take
`options: Self::Options` last in initial, update, merge and finalize.
Return a nullable primitive or a one-row array per group. Initialize
an identity and make merge associative. The adapter batches independent
groups and merges all the partials for each group.

The `State` derive encodes booleans, fixed-width integers up to 64 bits,
floats and options in field order. For other encodings implement
`State::encode` and `State::decode`. Reject trailing or malformed bytes.
Leave space for the host fingerprint in the 1 MiB state limit.

## Reuse

The host can reuse an instance after each successful call. It can also
discard one at any time. Keep all aggregate state in the returned bytes.
Return an input clone when useful. Never retain one in a global. Each
input buffer keeps the request allocation alive. If a clone survives
release, the instance traps and the host discards the result. Add
`single_call` to an attribute for a fresh instance on every call.

Return `Err(String)` for a diagnostic. The SDK truncates it to 4 KiB
on a UTF-8 boundary. A panic traps. Either failure ends the call.

An aggregate takes at least one varying input and at most one trailing
`NOT AGGREGATE` parameter. For a constant outside the `Option<T>` shorthand,
declare its SQL type explicitly and take a one-row Arrow array, borrowed
for a window and owned for aggregate `Options`. An aggregate can also
return a one-row Arrow array as `Output`.
