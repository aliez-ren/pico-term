#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FONT="chill7"
OUT_UF2=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --font)
      shift
      FONT="${1:?missing font name (chill7 or boutique9)}"
      shift
      ;;
    --font=*)
      FONT="${1#--font=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--font chill7|boutique9] [output.uf2]"
      exit 0
      ;;
    *)
      OUT_UF2="$1"
      shift
      ;;
  esac
done

case "$FONT" in
  chill7|7|chill)
    CARGO_FEAT_ARGS=(--no-default-features --features font-chill7)
    ;;
  boutique9|9|boutique)
    CARGO_FEAT_ARGS=(--no-default-features --features font-boutique9)
    ;;
  *)
    echo "Unknown font '$FONT' (expected: chill7 or boutique9)" >&2
    exit 1
    ;;
esac

OUT_UF2="${OUT_UF2:-$ROOT_DIR/pico-rex.uf2}"

"$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
if [[ ! -f "$ROOT_DIR/poc/out-rp2350/lib/libghostty-vt.a" || "$ROOT_DIR/scripts/build-libghostty-vt.sh" -nt "$ROOT_DIR/poc/out-rp2350/lib/libghostty-vt.a" ]]; then
  "$ROOT_DIR/scripts/build-libghostty-vt.sh" rp2350
fi

(
  cd "$ROOT_DIR/firmware"
  echo "Building RP2350 firmware with font=$FONT (${CARGO_FEAT_ARGS[*]}) ..."
  cargo build --release "${CARGO_FEAT_ARGS[@]}"
  ELF="target/thumbv8m.main-none-eabihf/release/pico-rex-fw"
  llvm-size "$ELF"
  picotool uf2 convert -t elf "$ELF" "$OUT_UF2" --family rp2350-arm-s
  picotool info -a "$OUT_UF2"
)

echo "Built UF2 firmware ($FONT): $OUT_UF2"
