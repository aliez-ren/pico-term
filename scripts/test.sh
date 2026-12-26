#!/usr/bin/env bash
# Builds the tests for the board and runs them in picocalc-sim.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $# -gt 0 ]]; then
  echo "Usage: $0"
  [[ "$1" == -h || "$1" == --help ]]
  exit
fi

# As in sim.sh.
if [[ -n "${PICOCALC_SIM_BUILD:-}" ]]; then
  SIM="$PICOCALC_SIM_BUILD/picocalc-sim"
else
  SIM="$(nix build "$ROOT_DIR#picocalc-sim" --no-link --print-out-paths)/bin/picocalc-sim"
fi

"$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
"$ROOT_DIR/scripts/link-tailfeather.sh"

out="$(mktemp -d)"
sim_pid=""
trap '[[ -z "$sim_pid" ]] || kill "$sim_pid" 2>/dev/null || true; rm -rf "$out"' EXIT

(
  cd "$ROOT_DIR/firmware"
  cargo build --release --bin selftest --features selftest
  picotool uf2 convert -t elf target/thumbv8m.main-none-eabihf/release/selftest "$out/selftest.uf2" \
    --family rp2350-arm-s
)
echo "Running the tests ..."
"$SIM" --board pico2_w --flash none --no-card --no-wifi --headless --unthrottled --fast --console \
  -t 300 "$out/selftest.uf2" >"$out/log" 2>&1 &
sim_pid=$!
# The firmware cannot quit picocalc-sim, which gives up by itself after 300 seconds.
while kill -0 "$sim_pid" 2>/dev/null && ! grep -qE '^(All [0-9]+ tests passed|Tests stopped)' "$out/log"; do
  sleep 0.2
done
kill "$sim_pid" 2>/dev/null || true
wait "$sim_pid" 2>/dev/null || true
sim_pid=""
cat "$out/log"
if ! grep -qE '^All [0-9]+ tests passed' "$out/log"; then
  echo "The tests failed" >&2
  exit 1
fi
