#!/usr/bin/env bash
# Builds the web page: the firmware in the emulator, in a browser, with Tailscale as its network.
# Static files for any web server.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT_DIR/dist"
BUILD=1

usage() {
  cat <<USAGE
Usage: $0 [--no-build] [output folder]

  --no-build   use the last pico-term.uf2

The output folder is dist/ unless you name another; what an earlier run left in it is replaced.
USAGE
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-build) BUILD=0; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) usage >&2; exit 2 ;;
    *) OUT="$1"; shift ;;
  esac
done

# Only an empty folder, or one that this script made.
if [[ -e "$OUT" && ! -f "$OUT/sim-worker.js" && -n "$(ls -A "$OUT")" ]]; then
  echo "$OUT has other files in it" >&2
  exit 1
fi

if [[ $BUILD == 1 ]]; then
  "$ROOT_DIR/scripts/build-uf2.sh"
fi
page="$(nix build "$ROOT_DIR#web" --no-link --print-out-paths)"

rm -rf "$OUT"
cp -rL --no-preserve=mode "$page" "$OUT"
gzip -9nc "$ROOT_DIR/pico-term.uf2" >"$OUT/firmware.uf2.gz"
mkdir "$OUT/dictionaries"
for dictionary in "$ROOT_DIR"/poc/dicts/*.DIC.gz; do
  if [[ -f "$dictionary" ]]; then
    cp "$dictionary" "$OUT/dictionaries/"
  else
    echo "Without dictionaries for the input methods: scripts/build-ime-dicts.py makes them" >&2
  fi
done
echo "Built the page in $OUT ($(du -sh "$OUT" | cut -f1))"
