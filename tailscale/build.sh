#!/usr/bin/env bash
# Builds the Tailscale login firmware: build.sh [output.uf2]
# BIN=tsprobe builds the firmware for test/run.sh, which sets the variables that needs.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${BIN:-tslogin}"
OUT_UF2="$(realpath -m "${1:-$ROOT_DIR/$BIN.uf2}")"

"$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
cd "$ROOT_DIR/tailscale"
# TAILFEATHER: a folder with your own patched sources to use instead.
if [[ -n "${TAILFEATHER:-}" ]]; then
  ln -sfn "$(realpath "$TAILFEATHER")" tailfeather
else
  # Nix does not replace a link to a folder of your own.
  rm -f tailfeather
  nix build "$ROOT_DIR#tailfeather" --out-link tailfeather
fi

# No time server may set the clock back before this.
export BUILD_EPOCH="${BUILD_EPOCH:-$(date +%s)}"
features=()
[[ "$BIN" == tsprobe ]] && features=(--features probe)
cargo build --release --bin "$BIN" ${features[@]+"${features[@]}"}
cp "target/thumbv8m.main-none-eabihf/release/$BIN" "${OUT_UF2%.uf2}.elf"
picotool uf2 convert -t elf "${OUT_UF2%.uf2}.elf" "$OUT_UF2" --family rp2350-arm-s
echo "Built $OUT_UF2"
