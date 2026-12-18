#!/usr/bin/env bash
# Builds avenger-chart-web, which draws charts, and avenger-query-web, which holds its library and
# runs the documents' graphs, and writes the runtime that the CLI embeds into runtime/: each
# WebAssembly module as gzip, with wasm-bindgen's glue, avenger-chart-web's `<avenger-chart>`
# element, and RUNTIME, the Git trees of the libraries and of the crates that read the CLI's
# graphs, which survive a rebase, DataFusion's version, and the chart format's version, which the
# CLI's tests check against its checkout. Commit the changes of those crates first. The files are
# one snapshot, so the glue, the element, the client, the worker, and the modules always match.
#
# Usage: scripts/build-runtime.sh
#
# Rebuild after a change of one of those crates or of the chart format. The build needs wasm-pack
# and wasm-opt. See avenger-chart-web/README.md for tool selection.
set -euo pipefail

quarto2="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$quarto2/../.." && pwd)"
out="$quarto2/runtime"
# The library, the crates that read the graphs that the CLI writes and run their events, and the
# crates that evaluate and draw a chart, its widgets, its maps, and its images, whose trees
# RUNTIME records.
trees=(avenger-chart-web avenger-query-web avenger-query-graph avenger-sql-js-functions avenger-sql-external-functions avenger-sql-wasm-functions-interface avenger-sql-wasm-functions avenger-sql-wasm-functions-browser avenger-lock avenger-streaming avenger-chart-datafusion avenger-selection avenger-selection-datafusion avenger-datafusion-shared avenger-datafusion-recursive avenger-datafusion-if avenger-datafusion-group-rows avenger-datafusion-transforms avenger-sql avenger-chart avenger-chart-eval avenger-layout avenger-coords avenger-guides avenger-scales avenger-chart-app avenger-style avenger-widgets avenger-geo avenger-guides-geo avenger-image avenger-wgpu)
dirty=$(git -C "$repo" status --porcelain -- "${trees[@]}" | head -n 1)
if [[ -n "$dirty" ]]; then
  echo "build-runtime.sh: commit the changes of ${trees[*]} first" >&2
  exit 1
fi
build="$(mktemp -d)"
trap 'rm -rf "$build"' EXIT

# A page whose charts run again in it loads avenger-query-web's library, which runs the documents'
# graphs, so its charts filter by their selections without a server. The other pages load
# avenger-chart-web's, which is smaller. avenger-chart-web builds for size, since a page loads it
# to draw its charts. avenger-query-web builds for speed, since its graphs run again at each
# interaction and at each frame of a chart that reads its events.
for build_of in avenger-chart-web:size avenger-query-web:speed; do
  crate="${build_of%%:*}"
  stem="${crate//-/_}"
  "$repo/avenger-chart-web/scripts/build.sh" "$crate" "$build/$crate" "${build_of#*:}"
  gzip -9n -c "$build/$crate/${stem}_bg.wasm" >"$out/${stem}_bg.wasm.gz"
  cp "$build/$crate/$stem.js" "$out/$stem.js"
done
cp "$repo/avenger-chart-web/element/avenger-chart.js" "$out/"
cp "$build/avenger-query-web/"{avenger-query,avenger-query-worker,avenger-views}.js "$out/"
format=$(sed -n 's/^pub const FORMAT_VERSION: u32 = \([0-9]*\);/\1/p' "$repo/avenger-chart/src/codec.rs")
datafusion=$(awk '/^name = "datafusion"$/ { getline; gsub(/version = |"/, ""); print; exit }' "$repo/Cargo.lock")
: >"$out/RUNTIME"
for name in "${trees[@]}"; do
  printf '%s %s\n' "$name" "$(git -C "$repo" rev-parse "HEAD:$name")" >>"$out/RUNTIME"
done
printf 'datafusion %s\nformat %s\n' "$datafusion" "$format" >>"$out/RUNTIME"
cat "$out/RUNTIME"
