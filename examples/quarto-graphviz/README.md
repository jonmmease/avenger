# Lay out a dependency graph with Graphviz

Open [the report](pipeline.av.qmd) in Avenger. Select a step to highlight its direct prerequisites.
The checkbox changes the edges and runs the layout again.

```sh
avenger view --allow-wasm pipeline.av.qmd
```

Run the [SQL query](positions.av.sql) to see the coordinates of two independent graphs.
Both graphs use the same node IDs. The project includes the compiled module.
Only run modules you trust.

```sh
avenger query --offline --allow-wasm -f positions.av.sql
avenger check --run --allow-wasm pipeline.av.qmd
```

For Quarto 2, install the [Avenger extension](../../avenger-cli/quarto2).
Render the page with `AVENGER_ALLOW_WASM=1`. Include `_avenger/**` and
`THIRD_PARTY_NOTICES.txt` in site resources. The browser runs the function in
the query worker. The page uses no JavaScript function modules.

## From rows to positions

Each row describes a node and its parent IDs. The window function receives
one graph at a time in ID order. It calls Graphviz's dot layout and returns
one struct per row. Coordinates are node centers in points, with y increasing
upward. The [C adapter](guest/guest.c) uses generated names for Graphviz.
It never parses user-supplied DOT.

The report materializes the coordinates in `positions`. A click changes the
colors downstream of that table. Changing the prerequisites changes the
window input. Avenger joins parent IDs back to the table for straight line
segments and draws the labels and fixed 54 by 36 point boxes. The plot
domains fit both versions of this pipeline.

IDs must be unique within a partition. The adapter rejects null IDs,
null elements and unknown parents. A null list means no prerequisites.
Repeated parents add parallel edges and can affect layout. Cycles are
valid. The example rejects more than 5,000 nodes or 10,000 edges per
partition. A smaller graph can still exceed the execution budget.

## Rebuild the module

Run these commands here in the Avenger checkout. Set `WASI_SDK_PATH` to
an absolute path to the unpacked [WASI SDK 29.0](https://github.com/WebAssembly/wasi-sdk/releases/tag/wasi-sdk-29).
The first command downloads the source archive. The second builds offline
from a fresh extraction and uses the [C header](../../avenger-cli/templates/wasm/c/avenger.h).
The script uses Bash, curl, shasum and tar with XZ support. Set `AVENGER` to
an absolute CLI path to test a local build.

```sh
bash guest/build.sh fetch
bash guest/build.sh
python3 test.py
```

The build checks the archive digest before extraction. It links only the
static dot plugin and the supporting libraries. The reactor runs its
initializer once per partition. The [local definitions](guest/isolated.c)
give this build of libc an empty environment and a fixed clock, reject
file operations and trap on exit. They depend on the SDK's internal import
signatures. Check those signatures again when changing SDK versions.

The script validates the module and runs the query and report before replacing
`functions/graphviz.wasm`. Commit the module with any adapter changes.
For a release check, start with a clean checkout, run the commands above
and confirm that `git diff --exit-code -- functions/graphviz.wasm` passes.
Two clean builds in different directories on macOS arm64 with WASI SDK
29.0 produced the same 619,985 bytes (230,908 bytes with `gzip -9n`).
The SHA-256 digest is
`ab056cc0772193e6a806dd9a158cd140971a0213ec165bd9771fbc70e95ec71f`.

See the [source links, licenses and notices](THIRD_PARTY_NOTICES.txt).
