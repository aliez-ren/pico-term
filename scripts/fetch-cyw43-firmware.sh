#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/poc/cyw43-firmware"
BASE_URL="https://raw.githubusercontent.com/embassy-rs/embassy/main/cyw43-firmware"

mkdir -p "$OUT_DIR"

for f in 43439A0.bin 43439A0_clm.bin nvram_rp2040.txt; do
  if [[ ! -f "$OUT_DIR/$f" ]]; then
    echo "Downloading $f ..."
    curl -fSL "$BASE_URL/$f" -o "$OUT_DIR/$f"
  fi
done

ls -lh "$OUT_DIR"
