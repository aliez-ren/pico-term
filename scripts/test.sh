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

"$ROOT_DIR/scripts/link-tailfeather.sh"

out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT

(
  cd "$ROOT_DIR/firmware"
  cargo build --release --bin selftest --features selftest
  picotool uf2 convert -t elf target/thumbv8m.main-none-eabihf/release/selftest "$out/selftest.uf2" \
    --family rp2350-arm-s
)
# Each emulator has one part of the tests, as it runs on one processor of this computer.
parts="$(nproc 2>/dev/null || sysctl -n hw.ncpu)"
((parts <= 16)) || parts=16

# Runs one part, and writes what it prints to $out/<part>.log.
run_part() {
  local part="$1" log="$out/$1.log" script="$out/$1.script" sim_pid=""
  trap '[[ -z "$sim_pid" ]] || kill "$sim_pid" 2>/dev/null || true' EXIT
  # The most that Core 1 uses of its stack, from 0x20082000 down. With --protection the emulator faults
  # if that is too much, as the board does.
  mkfifo "$script"
  "$SIM" --board pico2_w --flash none --no-card --no-wifi --headless --unthrottled --fast --protection --console \
    --script "$script" -t 300 "$out/selftest.uf2" >"$log" 2>&1 &
  sim_pid=$!
  exec 3>"$script"
  echo "debug on stack-overflow 0x20082000 core 1 log" >&3
  wait_for '^Which part'
  echo "uart0 send $part/$parts\n" >&3
  # The firmware cannot quit picocalc-sim, which gives up by itself after 300 seconds.
  wait_for '^(All [0-9]+ tests passed|Tests stopped)'
  if kill -0 "$sim_pid" 2>/dev/null; then
    printf '%s\n' "debug stops" quit >&3
    for _ in $(seq 50); do kill -0 "$sim_pid" 2>/dev/null || break; sleep 0.1; done
  fi
  exec 3>&-
}

# Waits until the log of `run_part` has such a line, or the emulator is gone.
wait_for() {
  while kill -0 "$sim_pid" 2>/dev/null && ! grep -qE "$1" "$log"; do sleep 0.1; done
}

echo "Running the tests in $parts parts ..."
pids=()
trap 'kill ${pids[@]+"${pids[@]}"} 2>/dev/null || true; wait; rm -rf "$out"' EXIT
for ((part = 0; part < parts; part++)); do
  (run_part "$part") &
  pids+=($!)
done
wait "${pids[@]}" || true

failed=0 passed=0 all=0 core1=0
for ((part = 0; part < parts; part++)); do
  log="$out/$part.log"
  cat "$log"
  if result="$(grep -E '^All [0-9]+ tests passed' "$log")"; then
    read -r _ count _ _ _ all _ <<<"$result"
    passed=$((passed + count))
  else
    failed=1
  fi
  used="$(grep -oE 'core 1 has been [0-9]+' "$log" | tail -1)" used="${used##* }"
  # Without that, nobody knows.
  used="${used:-99999}"
  ((used <= core1)) || core1="$used"
done
if ((failed || passed == 0 || passed != all)); then
  echo "The tests failed" >&2
  exit 1
fi
echo "All $passed tests passed"
echo "Core 1 used $core1 of its 10240 bytes of stack"
if ((core1 > 10240)); then
  echo "The stack of Core 1 is too small" >&2
  exit 1
fi
