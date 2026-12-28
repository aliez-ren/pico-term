#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/poc/cyw43-firmware"
# A commit, so that every build has the same.
BASE_URL="https://raw.githubusercontent.com/embassy-rs/embassy/f343cd204b3655edbf367c9b347056e154a2f289/cyw43-firmware"

mkdir -p "$OUT_DIR"

for f in 43439A0.bin 43439A0_clm.bin nvram_rp2040.txt; do
  if [[ ! -f "$OUT_DIR/$f" ]]; then
    echo "Downloading $f ..."
    curl -fSL "$BASE_URL/$f" -o "$OUT_DIR/$f"
  fi
done

ls -lh "$OUT_DIR"
