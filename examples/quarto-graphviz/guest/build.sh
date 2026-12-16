#!/usr/bin/env bash
# Usage from guest/: bash build.sh fetch, then bash build.sh
set -euo pipefail
cd "$(dirname "$0")"
export LC_ALL=C
archive=graphviz-14.1.0.tar.xz
digest=d532ed4bf1449d0cfa44a532d033a8894290fd2d990afbc2a29091abcd2d9cb3
if [[ ${1:-} == fetch ]]; then
    curl -fsSL --retry 3 "https://gitlab.com/api/v4/projects/4207231/packages/generic/graphviz-releases/14.1.0/$archive" -o "$archive"
    echo "$digest  $archive" | shasum -a 256 -c -
    exit
fi
echo "$digest  $archive" | shasum -a 256 -c -
sdk="${WASI_SDK_PATH:?Set WASI_SDK_PATH to WASI SDK 29.0}"
grep -qx '29.0' "$sdk/VERSION" || { echo "Expected WASI SDK 29.0" >&2; exit 1; }
avenger=${AVENGER:-avenger}
work=$(mktemp -d ./build.XXXXXX)
trap 'rm -rf "$work"' EXIT
tar xf "$archive" -C "$work"
cp config.h isolated.c guest.c ../../../avenger-cli/templates/wasm/c/avenger.h "$work/"
(
    cd "$work"
    g=graphviz-14.1.0
    # Static dot plugin and its supporting libraries. Only one thread can use stdio.
    "$sdk/bin/clang" --target=wasm32-wasip1 -O2 -ffunction-sections -fdata-sections \
        -DNDEBUG '-Dflockfile(x)=((void)0)' '-Dfunlockfile(x)=((void)0)' \
        -DHAVE_CONFIG_H -D_WASI_EMULATED_SIGNAL -D_WASI_EMULATED_PROCESS_CLOCKS \
        -I. -I"$g" -I"$g/lib" -I"$g/lib/"{common,cgraph,pathplan,gvc,cdt} \
        -mexec-model=reactor -Wl,--fatal-warnings,--export-memory,--max-memory=268435456 \
        -Wl,-z,stack-size=4194304,--strip-all,--gc-sections \
        guest.c isolated.c "$g/lib/"{util,cdt,cgraph,common,gvc,dotgen,pathplan,pack,label,xdot,ortho}/*.c \
        "$g/lib/rbtree/red_black_tree.c" "$g/plugin/dot_layout/"*.c \
        -lwasi-emulated-signal -lwasi-emulated-process-clocks -o graphviz.wasm
    "$avenger" wasm check graphviz.wasm
    mkdir functions
    mv graphviz.wasm functions/
    cp ../../avenger.toml ../../positions.av.sql ../../pipeline.av.qmd .
    "$avenger" check --run --offline --allow-wasm positions.av.sql
    "$avenger" check --run --offline --allow-wasm pipeline.av.qmd
)
chmod 644 "$work/functions/graphviz.wasm"
mkdir -p ../functions
mv "$work/functions/graphviz.wasm" ../functions/graphviz.wasm
