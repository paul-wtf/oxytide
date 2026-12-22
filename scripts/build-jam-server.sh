#!/usr/bin/env bash
# Builds oxytide-jam-server for every platform we ship it for, as static binaries where the
# platform allows, into out/jam-server/. Needs rustup, zig and cargo-zigbuild.
set -euo pipefail
cd "$(dirname "$0")/.."

# target triple → release asset name
targets=(
  "x86_64-unknown-linux-musl oxytide-jam-server-linux-x86_64"
  "aarch64-unknown-linux-musl oxytide-jam-server-linux-aarch64"
  "armv7-unknown-linux-musleabihf oxytide-jam-server-linux-armv7"
  "riscv64gc-unknown-linux-musl oxytide-jam-server-linux-riscv64"
  "x86_64-pc-windows-gnu oxytide-jam-server-windows-x86_64.exe"
  "aarch64-pc-windows-gnullvm oxytide-jam-server-windows-aarch64.exe"
)

out=out/jam-server
mkdir -p "$out"
installed=$(rustup target list --installed)
failed=()
for entry in "${targets[@]}"; do
  read -r target name <<<"$entry"
  if ! grep -qx "$target" <<<"$installed"; then
    rustup target add "$target"
  fi
  exe=oxytide-jam-server
  [[ $target == *windows* ]] && exe=$exe.exe
  if cargo zigbuild --release -p jam-server --target "$target"; then
    cp "target/$target/release/$exe" "$out/$name"
    echo "built $out/$name"
  else
    echo "FAILED: $target" >&2
    failed+=("$target")
  fi
done

if ((${#failed[@]})); then
  echo "these targets did not build: ${failed[*]}" >&2
  exit 1
fi
