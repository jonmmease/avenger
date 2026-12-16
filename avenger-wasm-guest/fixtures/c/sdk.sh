#!/bin/sh
set -eu
cd "$(dirname "$0")"
compile() {
    "${WASI_SDK_PATH:?Set WASI_SDK_PATH}/bin/clang" --target=wasm32-wasip1 \
        -I../../../avenger-cli/templates/wasm/c -std=c11 -Wall -Wextra -Werror -pedantic \
        -O2 -nostartfiles -Wl,--no-entry,--export-memory,--max-memory=268435456,--strip-all \
        "$@"
}
probe=$(mktemp)
trap 'rm -f "$probe"' EXIT
compile probe.c -o "$probe"
node probe.mjs "$probe"
compile sdk.c -o "${1:-sdk.wasm}"
chmod 644 "${1:-sdk.wasm}"
