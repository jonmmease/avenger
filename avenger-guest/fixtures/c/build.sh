#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
ld="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/gcc-ld/wasm-ld"
object="$(mktemp)"
trap 'rm -f "$object"' EXIT
"${CLANG:-clang}" --target=wasm32 -Oz -ffreestanding -nostdlib -c square.c -o "$object"
"$ld" --no-entry --export-memory --export=av_alloc --export=av_call \
  --export=_initialize --strip-debug --max-memory=4194304 -o square.wasm "$object"
python3 - <<'PY'
from pathlib import Path
name = b'avenger:function'
signature = b'{"abi":0,"functions":[{"name":"default","kind":"Scalar","inputs":[{"ty":"Float64","constant":false}],"output":"Float64"}],"lifetime":"single_call"}'
payload = bytes([len(name)]) + name + signature
assert 128 <= len(payload) < 256
with Path("square.wasm").open("ab") as module:
    module.write(bytes([0, len(payload), 1]) + payload)
PY
