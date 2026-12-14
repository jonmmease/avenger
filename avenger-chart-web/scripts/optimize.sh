#!/usr/bin/env bash
# Optimize a wasm-bindgen module in place before compression or hashing.
set -euo pipefail

module="${1:?usage: optimize.sh MODULE | --check}"
wasm_opt="${WASM_OPT:-$(command -v wasm-opt || true)}"
if [[ -z "$wasm_opt" ]]; then
  for cached in "$HOME"/Library/Caches/.wasm-pack/wasm-opt-*/bin/wasm-opt \
                "${XDG_CACHE_HOME:-$HOME/.cache}"/.wasm-pack/wasm-opt-*/bin/wasm-opt; do
    if [[ -x "$cached" ]]; then
      wasm_opt="$cached"
      break
    fi
  done
fi
if [[ -z "$wasm_opt" ]]; then
  echo "optimize.sh: no wasm-opt; set WASM_OPT" >&2
  exit 1
fi

if [[ "$module" == --check ]]; then
  exec "$wasm_opt" --version
fi

build=$(mktemp -d "$module.tmp.XXXXXX")
trap 'rm -rf "$build"' EXIT

# Binaryen 117 can inline very large functions with a single caller. Limit
# that case to reduce peak memory during browser compilation. Keep ordinary
# inlining for frame updates, then merge similar functions to shrink the module.
"$wasm_opt" --all-features -O3 --one-caller-inline-max-function-size=0 \
  "$module" -o "$build/inlined.wasm"
"$wasm_opt" --all-features --merge-similar-functions \
  "$build/inlined.wasm" -o "$build/merged.wasm"
mv "$build/merged.wasm" "$module"
