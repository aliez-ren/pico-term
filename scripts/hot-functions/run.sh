#!/usr/bin/env bash
# Finds the order for the busiest functions in which they seldom push each other out of the cache of the flash.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$HERE/../.." && pwd)"

if [[ $# -gt 0 ]]; then
  cat <<USAGE
Usage: $0
FIRMWARE=ELF: a firmware to use instead of a new one. It has to be of these sources.
COUNT=48: how many functions. TRIES=1200: how often each search changes the order. SEEDS=: how many searches
there are at the same time, by default as many as there are processors, up to 16.

Runs the firmware in an emulator that writes down what it reads from the flash, with each kind of much output
that scripts/test-servers has. Then it tries many orders with that, and writes the best one into .hot of
firmware/memory.x, if it is much better than the one there is. This takes a few minutes, 1.2 GB on the disk, and 3 GB
of memory and a little for each search.

To be used when scripts/test-servers/run.sh says that there is less output or fewer frames than before, although
the code did not get slower. The size of a function that changes moves all those behind it.
USAGE
  exit
fi

source "$ROOT_DIR/scripts/find-sim.sh"
OUT="$ROOT_DIR/poc/hot-functions"
rm -rf "$OUT"
mkdir -p "$OUT/sim/tools/mkcard"
if [[ -z "${FIRMWARE:-}" ]]; then
  "$ROOT_DIR/scripts/build-uf2.sh" "$OUT/pico-term.uf2"
  FIRMWARE="$ROOT_DIR/firmware/target/thumbv8m.main-none-eabihf/release/pico-term-fw"
fi
# The build of a next firmware would take its place.
cp "$FIRMWARE" "$OUT/pico-term.elf"
export FIRMWARE="$OUT/pico-term.elf"

echo "Building the emulator that records ..."
sim="$(nix build --impure --no-link --print-out-paths --expr "
  (builtins.getFlake \"git+file://$ROOT_DIR\").packages.\${builtins.currentSystem}.picocalc-sim.overrideAttrs (old: {
    patches = old.patches ++ [ $HERE/record.patch ];
  })")"
ln -s "$sim/bin/picocalc-sim" "$OUT/sim/"
ln -s "$MKCARD" "$OUT/sim/tools/mkcard/"

kinds=(speed speed-program speed-part speed-log speed-cjk)
# How fast it is does not matter here.
RECORD=1 PICOCALC_SIM_BUILD="$OUT/sim" "$ROOT_DIR/scripts/test-servers/run.sh" "${kinds[@]}" || true
records=()
for kind in "${kinds[@]}"; do
  records+=("$OUT/$kind.record")
  mv "$ROOT_DIR/poc/servers/$kind/flash.record" "$OUT/$kind.record"
done

echo "Searching ..."
processors="$(getconf _NPROCESSORS_ONLN)"
cc -O3 -o "$OUT/search" "$HERE/search.c"
llvm-nm -S "$FIRMWARE" | grep -E '^[0-9a-f]+ [0-9a-f]+ ' >"$OUT/functions.nm"
result=0
"$OUT/search" "$OUT/functions.nm" "${COUNT:-48}" "${TRIES:-1200}" \
  "${SEEDS:-$((processors < 16 ? processors : 16))}" "${records[@]}" >"$OUT/order.txt" || result=$?
rm "${records[@]}"
# It is as good as it can be already.
[[ $result -ne 3 ]] || exit 0
[[ $result -eq 0 ]] || exit "$result"
python3 -I "$HERE/write.py" "$FIRMWARE" "$LIBGHOSTTY_VT/lib/libghostty-vt.a" <"$OUT/order.txt"
echo "firmware/memory.x has the new order. See if it is faster: ./scripts/test-servers/run.sh ${kinds[*]}"
