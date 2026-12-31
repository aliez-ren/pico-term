#!/usr/bin/env bash
# Runs the firmware in picocalc-sim against a Rex server and a herdr-core of its own, on this computer.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"

if [[ "${1:-}" == -* ]]; then
  cat <<USAGE
Usage: $0 [rex] [herdr-core] [speed] [speed-program] [speed-120mhz]
FIRMWARE=ELF: a firmware to use instead of a new one.

Uses a pane in the same way on each, at the same time. This needs the rex and hc commands, but does
not touch the servers that you use. Everything ends up in poc/servers/. "ok" lines are checked by
the script; the screenshots are to be looked at.

speed measures how long the app stands still at most, and how often it draws much output. That is in
the time of the emulator, so it does not matter how fast this computer is. speed-program does the same
with a program that paints the whole screen each time, and speed-120mhz the same as speed with a
firmware built with --lcd-120mhz. Without arguments, all but this one run.
USAGE
  exit
fi
[[ $# -gt 0 ]] || set -- rex herdr-core speed speed-program

if [[ -z "${SERVERS_TEST_TOOLS:-}" ]]; then
  export SERVERS_TEST_TOOLS=1
  exec nix shell --inputs-from "$ROOT_DIR" nixpkgs#openssh nixpkgs#python3 --command "$0" "$@"
fi

source "$ROOT_DIR/scripts/find-sim.sh"
export SIM MKCARD
mkdir -p "$ROOT_DIR/poc/servers"
build() { # NAME [OPTION]
  "$ROOT_DIR/scripts/build-uf2.sh" "${@:2}" "$ROOT_DIR/poc/servers/$1.uf2"
  cp "$ROOT_DIR/firmware/target/thumbv8m.main-none-eabihf/release/pico-term-fw" "$ROOT_DIR/poc/servers/$1.elf"
}
if [[ -z "${FIRMWARE:-}" ]]; then
  [[ " $* " != *" speed-120mhz "* ]] || build 120mhz --lcd-120mhz
  [[ "$*" == speed-120mhz ]] || build normal
fi

result=0 runs=()
for kind; do
  dir="$ROOT_DIR/poc/servers/$kind"
  rm -rf "$dir"
  mkdir -p "$dir"
  if [[ -n "${FIRMWARE:-}" ]]; then firmware="$(realpath "$FIRMWARE")"
  elif [[ "$kind" == speed-120mhz ]]; then firmware="$ROOT_DIR/poc/servers/120mhz.elf"
  else firmware="$ROOT_DIR/poc/servers/normal.elf"; fi
  FIRMWARE="$firmware" timeout 150 python3 -I "$HERE/test.py" "$kind" "$dir" >"$dir/test.log" 2>&1 & runs+=($!)
done
for run in "${runs[@]}"; do wait "$run" || result=1; done
for kind; do echo "$kind:"; cat "$ROOT_DIR/poc/servers/$kind/test.log"; done
exit $result
