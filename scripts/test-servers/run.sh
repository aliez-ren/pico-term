#!/usr/bin/env bash
# Runs the firmware in picocalc-sim against a Rex server and a herdr-core of its own, on this computer.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"

if [[ "${1:-}" == -* ]]; then
  cat <<USAGE
Usage: $0 [rex] [herdr-core]
FIRMWARE=UF2: a firmware to use instead of a new one.

Uses a pane in the same way on each, at the same time. This needs the rex and hc commands, but does
not touch the servers that you use. Everything ends up in poc/servers/. "ok" lines are checked by
the script; the screenshots are to be looked at.
USAGE
  exit
fi
[[ $# -gt 0 ]] || set -- rex herdr-core

if [[ -z "${SERVERS_TEST_TOOLS:-}" ]]; then
  export SERVERS_TEST_TOOLS=1
  exec nix shell --inputs-from "$ROOT_DIR" nixpkgs#openssh nixpkgs#python3 --command "$0" "$@"
fi

# As in sim.sh.
if [[ -n "${PICOCALC_SIM_BUILD:-}" ]]; then
  SIM="$PICOCALC_SIM_BUILD/picocalc-sim"
  MKCARD="$PICOCALC_SIM_BUILD/tools/mkcard/picocalc-sim-mkcard"
else
  sim_package="$(nix build "$ROOT_DIR#picocalc-sim" --no-link --print-out-paths)"
  SIM="$sim_package/bin/picocalc-sim"
  MKCARD="$sim_package/bin/picocalc-sim-mkcard"
fi
export SIM MKCARD
if [[ -z "${FIRMWARE:-}" ]]; then
  "$ROOT_DIR/scripts/build-uf2.sh"
  FIRMWARE="$ROOT_DIR/pico-term.uf2"
fi
FIRMWARE="$(realpath "$FIRMWARE")"
export FIRMWARE

result=0 runs=()
for kind; do
  dir="$ROOT_DIR/poc/servers/$kind"
  rm -rf "$dir"
  mkdir -p "$dir"
  timeout 150 python3 -I "$HERE/test.py" "$kind" "$dir" >"$dir/test.log" 2>&1 & runs+=($!)
done
for run in "${runs[@]}"; do wait "$run" || result=1; done
for kind; do echo "$kind:"; cat "$ROOT_DIR/poc/servers/$kind/test.log"; done
exit $result
