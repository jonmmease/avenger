#!/usr/bin/env bash
# Builds avenger-chart-web (for size) and avenger-query-web (for speed) and writes the compiled
# WebAssembly modules (gzipped), their wasm-bindgen glue, and a RUNTIME manifest to OUT_DIR
# (default: ${AVENGER_QUARTO2_RUNTIME_DIR:-target/quarto2-runtime}).
#
# Usage:
#   scripts/build-runtime.sh [OUT_DIR]
#   scripts/build-runtime.sh --manifest
#
# Plain JavaScript files (avenger-chart.js, avenger-views.js, avenger-query.js,
# avenger-query-worker.js) are embedded directly by avenger-cli from their source folders and are
# not copied here.
#
# The build needs wasm-pack, wasm-opt (Binaryen version_134.a), wasi-sdk on Linux, and brotli.
# See avenger-chart-web/README.md for tool selection.
set -euo pipefail

quarto2="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$quarto2/../.." && pwd)"

trees=()
while IFS= read -r name; do
  [[ -n "$name" ]] && trees+=("$name")
done <"$quarto2/scripts/runtime-crates.txt"

emit_manifest() {
  for name in "${trees[@]}"; do
    printf '%s %s\n' "$name" "$(git -C "$repo" rev-parse "HEAD:$name")"
  done
  local format datafusion
  format=$(sed -n 's/^pub const FORMAT_VERSION: u32 = \([0-9]*\);/\1/p' "$repo/avenger-chart/src/codec.rs")
  datafusion=$(awk '/^name = "datafusion"$/ { getline; gsub(/version = |"/, ""); print; exit }' "$repo/Cargo.lock")
  printf 'datafusion %s\nformat %s\n' "$datafusion" "$format"
}

if [[ "${1:-}" == "--manifest" ]]; then
  emit_manifest
  exit 0
fi

out="${1:-${AVENGER_QUARTO2_RUNTIME_DIR:-$repo/target/quarto2-runtime}}"
mkdir -p "$out"

build="$(mktemp -d)"
trap 'rm -rf "$build"' EXIT

for build_of in avenger-chart-web:size avenger-query-web:speed; do
  crate="${build_of%%:*}"
  stem="${crate//-/_}"
  "$repo/avenger-chart-web/scripts/build.sh" "$crate" "$build/$crate" "${build_of#*:}"
  gzip -9n -c "$build/$crate/${stem}_bg.wasm" >"$out/${stem}_bg.wasm.gz"
  cp "$build/$crate/$stem.js" "$out/$stem.js"
done

commit="$(git -C "$repo" rev-parse HEAD)"
if [[ -n "$(git -C "$repo" status --porcelain -- "${trees[@]}")" ]]; then
  commit="${commit}-dirty"
fi
{
  printf 'commit %s\n' "$commit"
  emit_manifest
} >"$out/RUNTIME"
cat "$out/RUNTIME"
echo "wrote Quarto 2 runtime to $out"
