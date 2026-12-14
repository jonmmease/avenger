#!/usr/bin/env bash
# Build the renderer for the page and the combined SQL runtime for the two workers.
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$(mkdir -p "${1:-examples/sql-monaco/site/lib}" && cd "${1:-examples/sql-monaco/site/lib}" && pwd)"
avenger-chart-web/scripts/optimize.sh --check
llvm=/opt/homebrew/opt/llvm/bin
if [[ -x "$llvm/clang" ]]; then
  export CC_wasm32_unknown_unknown="$llvm/clang" AR_wasm32_unknown_unknown="$llvm/llvm-ar"
fi
wasm-pack build avenger-chart-web --target web --profile release-perf --no-opt --out-dir "$out"
avenger-chart-web/scripts/optimize.sh "$out/avenger_chart_web_bg.wasm"
wasm-pack build avenger-sql-web --target no-modules --profile release-perf --no-opt --out-dir "$out/sql"
avenger-chart-web/scripts/optimize.sh "$out/sql/avenger_sql_web_bg.wasm"
node avenger-sql-web/scripts/pack-workers.mjs "$out/sql" "$out/sql"
