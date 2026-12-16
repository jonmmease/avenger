#!/usr/bin/env bash
# Exercise the generated files outside the checkout, including paths with spaces.
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
avenger="${AVENGER:-$repo/target/release/avenger}"
sdk="${WASI_SDK_PATH:?Set WASI_SDK_PATH}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
ln -s "$sdk" "WASI SDK"
export WASI_SDK_PATH="$tmp/WASI SDK" AVENGER="$avenger"
export AVENGER_CACHE_DIR="$tmp/cache"
sh "$repo/avenger-wasm-guest/fixtures/c/sdk.sh" "$tmp/sdk.wasm"
cmp "$repo/avenger-wasm-guest/fixtures/c/sdk.wasm" "$tmp/sdk.wasm"

for language in c rust; do
    "$avenger" wasm init --offline --language "$language" "sample $language"
    mv "sample $language" "moved $language"
    (
        cd "moved $language"
        if [[ $language == c ]]; then
            CC=false CFLAGS=-invalid LDFLAGS=-invalid make
            cp function.wasm original
            for option in 'WASM_CFLAGS=-invalid' 'WASM_LDFLAGS=-Wl,--invalid' 'AVENGER=false'; do
                if make -B "$option"; then exit 1; fi
                cmp function.wasm original
            done
            if compgen -G 'function.wasm.*' >/dev/null; then exit 1; fi
            # Age all inputs except the header to isolate its Make dependency.
            touch -t 202001010000 function.c Makefile
            touch -t 202001010001 function.wasm
            touch avenger.h
            make
            test ! avenger.h -nt function.wasm
            WASI_SDK_PATH= make check
        else
            cp guest/Cargo.lock original
            (cd guest && cargo test --release --locked --lib --target-dir "$tmp/native")
            "$avenger" wasm build square
            "$avenger" wasm build square --offline
            cmp guest/Cargo.lock original
        fi
        "$avenger" wasm check function.wasm
        "$avenger" check example.av.sql
        if "$avenger" query -f example.av.sql; then exit 1; fi
        "$avenger" query --offline --allow-wasm --output csv -f example.av.sql > result.csv
        printf 'x,y\n-3.0,9.0\n,\n2.0,4.0\n' | diff - result.csv
        if [[ $language == c ]]; then WASI_SDK_PATH= make clean; fi
    )
done
