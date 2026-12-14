#!/usr/bin/env bash
# Build the renderer for the page and the combined SQL runtime for the two workers.
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$(mkdir -p "${1:-examples/sql-monaco/site/lib}" && cd "${1:-examples/sql-monaco/site/lib}" && pwd)"
llvm=/opt/homebrew/opt/llvm/bin
if [[ -x "$llvm/clang" ]]; then
  export CC_wasm32_unknown_unknown="$llvm/clang" AR_wasm32_unknown_unknown="$llvm/llvm-ar"
fi
wasm-pack build avenger-chart-web --target web --profile release-perf --no-opt --out-dir "$out"
wasm-pack build avenger-sql-web --target no-modules --profile release-perf --no-opt --out-dir "$out/sql"
node avenger-sql-web/scripts/pack-workers.mjs "$out/sql" "$out/sql"
