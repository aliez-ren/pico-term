#!/usr/bin/env bash
# Builds the demo page: the firmware in the emulator, in a browser. Static files for any web server.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT_DIR/dist"
BUILD=1

usage() {
  cat <<USAGE
Usage: $0 [--no-build] [output folder]

  --no-build   use the last pico-rex.uf2

The output folder is dist/ unless you name another; what an earlier run left in it is replaced.
Runs on x86_64 Linux, in \`nix develop\`.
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
  "$ROOT_DIR/scripts/build-uf2.sh" --font chill7
fi
page="$(nix build "$ROOT_DIR#web" --no-link --print-out-paths)"

rm -rf "$OUT"
cp -rL --no-preserve=mode "$page" "$OUT"
gzip -9nc "$ROOT_DIR/pico-rex.uf2" >"$OUT/firmware.uf2.gz"
echo "Built the page in $OUT ($(du -sh "$OUT" | cut -f1))"
