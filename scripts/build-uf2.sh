#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_UF2="${1:-$ROOT_DIR/pico-rex.uf2}"

"$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
if [[ ! -f "$ROOT_DIR/poc/out-rp2350/lib/libghostty-vt.a" ]]; then
  "$ROOT_DIR/scripts/build-libghostty-vt.sh" rp2350
fi

(
  cd "$ROOT_DIR/firmware"
  cargo build --release
  ELF="target/thumbv8m.main-none-eabihf/release/pico-rex-fw"
  llvm-size "$ELF"
  picotool uf2 convert -t elf "$ELF" "$OUT_UF2" --family rp2350-arm-s
  picotool info -a "$OUT_UF2"
)

echo "Built UF2 firmware: $OUT_UF2"
