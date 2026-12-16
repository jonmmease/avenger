# Avenger Wasm ABI 0

A bundle is an import-free core WebAssembly 2 module of up to 8 MiB.
Export one wasm32 `memory` with a declared maximum of at most 4,096 pages.
A `funcref` table must declare a maximum of at most 65,536 entries.
The module can have at most one table. Omit the start section.
Include exactly one `avenger:function` custom section with at most 64 KiB
of UTF-8 JSON. For example, a function that squares a column declares

```json
{"abi":0,"lifetime":"reusable","functions":[{"name":"default","kind":"Scalar","inputs":[{"ty":"Float64","constant":false}],"output":"Float64"}]}
```

List one or more functions in dispatch order. Names are nonempty,
case-sensitive and unique. SQL selects a name with `OPTIONS (entry_point =
'name')` and otherwise selects `default`. The host checks the selected
signature and writes its zero-based index into the request at byte 40.
Dispatch on this index before reading the arguments, including for all
four aggregate operations. Return zero for an unknown index. This list is
independent of the Wasm function table. The lifetime applies to the module.

The kind is `Scalar`, `Window` or `Aggregate`. Ordered input and output types
use `Boolean`, `Int64`, `Float64`, `String`, `Bytes`, `Numeric`, `BigNumeric`,
`Date`, `Timestamp`, `{"Array":"Int64"}` or `{"Struct":[["x","Float64"]]}`.
Arrays cannot directly contain arrays. Field order matters and names must
be unique under ASCII case folding. Each signature has at most 1,024 nodes
and each branch has at most 32 levels. All values are nullable.

## Lifecycle

The host calls the optional `_initialize()` once. It calls `av_alloc(size)`
to obtain a 16-byte aligned request address, writes the frame and calls
`av_call(address)` for a reply address. Arguments and results use i32.
A null address means failure. The host copies a valid reply before it calls
`av_release()` once on success for a `reusable` instance. Initialization
and release return no values. A `single_call` module can omit release.
A failure at any stage discards the instance. Assume eviction between calls.
Carry aggregate state in the frame. Never depend on cached globals.

## Layout

All integers use little endian. Each row below lists consecutive u32
words. Pointers are absolute byte offsets in linear memory. Align pointers
to the width of the target up to 16 bytes and use zero for empty spans.
Zero all reserved words. Requests and expanded replies each have a 64 MiB
limit. Repeated references count once per occurrence.

```text
Request (48 bytes)
  0  operation  rows       groups     input_count
 16  inputs     ranges     states     state_offsets
 32  state_data data_bytes entry      0

Reply (32 bytes)
  0  tag        count      pointer    data
 16  data_bytes 0          0          0

ArrowArray (64 bytes, aligned to 8)
  0  length     0          null_count 0
 16  0          0          buffers    0
 32  children   0          buffer_ptr child_ptr
 48  0          0          0          0
```

`inputs` points to an array of descriptor pointers in signature order.
Constants have length one. Varying columns have length `rows` in scalar
(1), partition (2) and update (4) calls. Set their pointers and `rows`
to zero in initialize (3), merge (5) and finalize (6) calls.
Only aggregate calls use `groups`. Update and merge pass `groups + 1`
monotone range boundaries from zero through the number of rows or partial
states respectively. Update and finalize take one state per group.
Initialize takes none. A nonempty state vector uses `states + 1` monotone
byte offsets from zero through `data_bytes`. Limit each state to 1 MiB.

Reply tag 1 returns a descriptor pointer and row count for scalar or
partition, or group count for finalize. Tag 2 returns group count, state
offsets pointer, data pointer and total bytes for the other aggregate
operations. Tag 3 uses the count word for a positive error code, the
pointer for UTF-8 text and the data word for its byte length (at most
4,096). Zero unused words.

Descriptor pointers address tables of u32 pointers. The first buffer
holds validity bits, least significant bit first. Omit it when all rows
are valid. Structs have only validity and one child per field. Lists
also have i32 offsets and one child. Strings and bytes have offsets
and a third buffer of UTF-8 or binary data. Offsets start at zero and
include the terminal offset. Other types have a second buffer of packed
bits, signed integers or IEEE doubles. Dates count i32 days from the
Unix epoch. Timestamps count i64 UTC microseconds from that epoch.
Decimal values are signed 128- or 256-bit integers with precision and
scale (38,9) or (76,38). Clear unused bits and null payloads, give null
lists and strings empty spans and mask every child of a null struct.

[Golden tests](../avenger-wasm/tests/abi.rs) include the full core module
prefix, metadata and a scalar request at address 64. Its first eight
bytes are `01 00 00 00 02 00 00 00` for two input rows.

Scalar parameters are always columns. Limit a frame to one million
rows, groups and partials each. Empty merge ranges produce the identity
state. The host accounts for the expanded size of Arrow string views
when checking its output budget.
