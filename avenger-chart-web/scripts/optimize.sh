#!/usr/bin/env bash
# Optimize a wasm-bindgen module in place before compression or hashing.
set -euo pipefail

module="${1:?usage: optimize.sh MODULE | --check}"
release=version_134.a
cached="${XDG_CACHE_HOME:-$HOME/.cache}/avenger/binaryen/$release/bin/wasm-opt"
wasm_opt="${WASM_OPT:-}"
if [[ -z "$wasm_opt" ]]; then
  if [[ -x "$cached" ]]; then
    wasm_opt="$cached"
  else
    wasm_opt=wasm-opt
  fi
fi
version=$("$wasm_opt" --version 2>/dev/null || true)
# Linux release tarballs print "wasm-opt version 134" without the tag suffix.
if [[ "$version" != "wasm-opt version 134 ($release)" && "$version" != "wasm-opt version 134" ]]; then
  echo "optimize.sh: expected Binaryen $release, found ${version:-no wasm-opt}." >&2
  echo "Set WASM_OPT to the wasm-opt executable from https://github.com/WebAssembly/binaryen/releases/tag/$release" >&2
  exit 1
fi
if [[ "$module" == --check ]]; then
  echo "$version"
  exit 0
fi

build=$(mktemp -d "$module.tmp.XXXXXX")
trap 'rm -rf "$build"' EXIT

# Tail calls let merged wrappers release their stack frames during recursive
# plan decoding. --all-features also enables compact imports, which WebKit
# rejects. Keep the same features in both passes.
features=(
  --enable-tail-call --enable-reference-types --enable-gc
  --enable-bulk-memory --enable-multivalue --enable-sign-ext
  --enable-nontrapping-float-to-int --enable-mutable-globals --enable-simd
)
# Limit single-caller inlining to reduce peak browser compilation memory.
"$wasm_opt" "${features[@]}" -O3 --one-caller-inline-max-function-size=0 \
  "$module" -o "$build/inlined.wasm"
"$wasm_opt" "${features[@]}" --merge-similar-functions \
  "$build/inlined.wasm" -o "$build/merged.wasm"
mv "$build/merged.wasm" "$module"
