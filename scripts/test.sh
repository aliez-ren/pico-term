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
# The most that Core 1 uses of its stack, from 0x20082000 down. With --protection the emulator faults
# if that is too much, as the board does.
mkfifo "$out/script"
"$SIM" --board pico2_w --flash none --no-card --no-wifi --headless --unthrottled --fast --protection --console \
  --script "$out/script" -t 300 "$out/selftest.uf2" >"$out/log" 2>&1 &
sim_pid=$!
exec 3>"$out/script"
echo "debug on stack-overflow 0x20082000 core 1 log" >&3
# The firmware cannot quit picocalc-sim, which gives up by itself after 300 seconds.
while kill -0 "$sim_pid" 2>/dev/null && ! grep -qE '^(All [0-9]+ tests passed|Tests stopped)' "$out/log"; do
  sleep 0.2
done
if kill -0 "$sim_pid" 2>/dev/null; then
  printf '%s\n' "debug stops" quit >&3
  for _ in $(seq 50); do kill -0 "$sim_pid" 2>/dev/null || break; sleep 0.1; done
fi
exec 3>&-
kill "$sim_pid" 2>/dev/null || true
wait "$sim_pid" 2>/dev/null || true
sim_pid=""
cat "$out/log"
if ! grep -qE '^All [0-9]+ tests passed' "$out/log"; then
  echo "The tests failed" >&2
  exit 1
fi
core1="$(grep -oE 'core 1 has been [0-9]+' "$out/log" | tail -1)" core1="${core1##* }"
echo "Core 1 used ${core1:-no} of its 10240 bytes of stack"
if ((${core1:-9999} > 10240)); then
  echo "The stack of Core 1 is too small" >&2
  exit 1
fi
