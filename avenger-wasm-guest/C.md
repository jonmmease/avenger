# Write a Wasm function in C

[avenger.h](../avenger-cli/templates/wasm/c/avenger.h) targets C11 with Clang for wasm32.
Copy the header beside your C source. Keep the copyright notice with your copy.
The [Rust SDK](README.md) and this header use the same [ABI](../avenger-wasm-abi/README.md).

Run `avenger wasm init --language c square-c` for a starter with a Makefile
and a query. The [Graphviz example](../examples/quarto-graphviz) shows how
to link a C library and return a struct for each row of a window partition.

## A batch of values

Define a handler, then declare the SQL signature once in one translation unit.
The macro exports the allocator and dispatcher and embeds the signature.
Other files can include the header without declaring a module.

```c
#include "avenger.h"

static av_reply *twice(const av_request *r) {
    const av_array *x = r->inputs[0];
    av_array *out = av_new_f64(r->rows);
    if (!out) return NULL;
    for (uint32_t i = 0; i < r->rows; ++i) {
        if (av_is_null(x, i)) {
            if (!av_set_null(out, i)) return NULL;
        } else {
            av_f64(out)[i] = 2 * av_read_f64(x)[i];
        }
    }
    return av_result(out);
}

AV_FUNCTION(twice, Scalar, "Float64", AV_COLUMN("Float64"));
```

Save the example as `twice.c`. Set `WASI_SDK_PATH` to the directory of
[WASI SDK 29](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-29).

```sh
"$WASI_SDK_PATH/bin/clang" --target=wasm32-wasip1 -std=c11 -O2 -nostartfiles \
  -Wl,--no-entry,--export-memory,--max-memory=268435456 twice.c -o twice.wasm
avenger wasm check twice.wasm
```

The host accepts a self-contained module. Calls to files or standard output can
introduce WASI imports. Use `av_error` for diagnostics. The example has no
constructors. Libraries with constructors need a reactor initializer.

```sql
CREATE FUNCTION twice(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'twice.wasm';
```

## Named entries

Use one ordered list to generate both signatures and dispatch. This excerpt
uses two handlers from the [compiled example](fixtures/c/sdk.c).

```c
#define FUNCTIONS(F) \
    F("positive", positive, Scalar, "Boolean", AV_COLUMN("Float64")), \
    F("total", sum_zero, Aggregate, "Float64", AV_COLUMN("Float64"))
AV_MODULE(FUNCTIONS);
```

Select an entry with `OPTIONS (entry_point = 'total')` in SQL. The default
name is `default`. Use simple ASCII identifiers in double quotes for entry
and field names. Use ABI type strings and nest them with `AV_LIST`,
`AV_STRUCT` and `AV_FIELD`. Use `AV_NO_INPUTS` for an empty parameter list.

## Handler contract

The host supplies a batch to a scalar and a complete ordered partition to a
window. Return one value per row in input order. A window or aggregate may
take an `AV_CONSTANT` argument. Declare it as `NOT AGGREGATE` in SQL and
read row zero. The other arguments are columns. Check for nulls first.
The helpers assume the declared schema and valid indices.

The host gives each call a fresh instance. Treat the input as read-only.
Keep all returned buffers, descriptors and offsets alive after returning.
Heap allocations last until the host copies the reply and discards the
instance. Never return stack storage. Use `av_error` with a UTF-8 C string
for a domain error. It copies up to 4,096 bytes on a character boundary.
Return NULL if an allocation fails.

- Read UTF-8 or binary data with `av_bytes_at`. Use the size even for strings.
  An empty span has a null pointer. List row i uses child zero and offsets
  i through i + 1, with the upper endpoint excluded. Struct fields use children
  in declaration order.
- Use `av_new_bool` and `av_set_bool` for packed bits. Use `av_new_fixed`
  for byte-width primitives. Set nulls before writing values. Leave masked
  values and unused bits zero. Mask each child of a null struct too.
- For raw arrays use `av_new_array` and fill each buffer and child per ABI 0.
  Omit the validity bitmap when all rows are valid. Use a null pointer for
  zero bytes. Even a zero-row list, string or byte column needs one zero offset.

## Aggregates

Keep state in the reply between calls. Initialize one identity per group.
For updates, read the previous state with `av_state_at` and process the
group's row range. For merges, combine the partial states in that range,
starting from the identity. Empty ranges are valid. Use `memcpy` for
unaligned state bytes. Return `av_states` with one more offset than groups.
Finalize by returning one output value per group with `av_result`.
See `sum_zero` in the compiled example for a sum with zero as the identity.

## Rebuild the test module

From the repository root, use Node and the SDK above. The script first
checks the wire layout and error handling, then builds the SQL fixture.

```sh
sh avenger-wasm-guest/fixtures/c/sdk.sh
cargo test --release --locked -p avenger-sql-project --test wasm c_sdk_dispatches_by_entry
```
