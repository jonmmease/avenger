#!/usr/bin/env bash
# Downloads the latest prebuilt Quarto 2 Wasm runtime bundle from GitHub Releases into OUT_DIR
# (default: ${AVENGER_QUARTO2_RUNTIME_DIR:-target/quarto2-runtime}).
#
# Usage: scripts/fetch-runtime.sh [OUT_DIR]
#
# Optional overrides:
#   AVENGER_RUNTIME_REPO  GitHub owner/repo (default: jonmmease/avenger)
#   AVENGER_RUNTIME_TAG   Release tag (default: quarto2-runtime-nightly)
set -euo pipefail

quarto2="$(cd "$(dirname "$0")/.." && pwd)"
repo_root="$(cd "$quarto2/../.." && pwd)"
out="${1:-${AVENGER_QUARTO2_RUNTIME_DIR:-$repo_root/target/quarto2-runtime}}"
gh_repo="${AVENGER_RUNTIME_REPO:-jonmmease/avenger}"
tag="${AVENGER_RUNTIME_TAG:-quarto2-runtime-nightly}"
url="https://github.com/${gh_repo}/releases/download/${tag}/quarto2-runtime.tar.gz"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading $url ..."
curl -fsSL "$url" -o "$tmp/quarto2-runtime.tar.gz"
mkdir -p "$tmp/unpacked"
tar -xzf "$tmp/quarto2-runtime.tar.gz" -C "$tmp/unpacked"

required=(
  avenger_chart_web_bg.wasm.gz
  avenger_chart_web.js
  avenger_query_web_bg.wasm.gz
  avenger_query_web.js
)
for file in "${required[@]}"; do
  if [[ ! -f "$tmp/unpacked/$file" ]]; then
    echo "fetch-runtime.sh: archive missing required file $file" >&2
    exit 1
  fi
done

mkdir -p "$out"
for file in "${required[@]}"; do
  mv -f "$tmp/unpacked/$file" "$out/$file"
done
if [[ -f "$tmp/unpacked/RUNTIME" ]]; then
  mv -f "$tmp/unpacked/RUNTIME" "$out/RUNTIME"
  cat "$out/RUNTIME"
fi
echo "installed Quarto 2 runtime to $out"
