#!/usr/bin/env bash
# Builds the firmware and runs it in picocalc-sim, as the UF2 a real PicoCalc gets.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CARD="$ROOT_DIR/poc/sd.img"
ELF="$ROOT_DIR/firmware/target/thumbv8m.main-none-eabihf/release/pico-rex-fw"
FONT_ARGS=()
SIM_ARGS=()
BUILD=1

usage() {
  cat <<USAGE
Usage: $0 [--font chill7|boutique9] [--no-build] [--new-card] [picocalc-sim options]

  --no-build   run the last pico-rex.uf2
  --new-card   make poc/sd.img again, losing the settings saved on it

Any other option goes to picocalc-sim, such as --scale 1.5, --screen-only, --card FILE,
--headless --script FILE or --gdb 3333. See nix run .#picocalc-sim -- --help.
The emulated PicoCalc reaches this computer's 127.0.0.1 at 10.0.2.2.
USAGE
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --font) FONT_ARGS=(--font "${2:?missing font name}"); shift 2 ;;
    --font=*) FONT_ARGS=("$1"); shift ;;
    --no-build) BUILD=0; shift ;;
    --new-card) rm -f "$CARD"; shift ;;
    -h|--help) usage; exit 0 ;;
    *) SIM_ARGS+=("$1"); shift ;;
  esac
done

# PICOCALC_SIM_BUILD: a build folder of your own picocalc-sim to use instead.
if [[ -n "${PICOCALC_SIM_BUILD:-}" ]]; then
  SIM="$PICOCALC_SIM_BUILD/picocalc-sim"
  MKCARD="$PICOCALC_SIM_BUILD/tools/mkcard/picocalc-sim-mkcard"
else
  sim_package="$(nix build "$ROOT_DIR#picocalc-sim" --no-link --print-out-paths)"
  SIM="$sim_package/bin/picocalc-sim"
  MKCARD="$sim_package/bin/picocalc-sim-mkcard"
fi
if [[ $BUILD == 1 ]]; then
  "$ROOT_DIR/scripts/build-uf2.sh" ${FONT_ARGS[@]+"${FONT_ARGS[@]}"}
fi

if [[ ! -f "$CARD" ]]; then
  files="$(mktemp -d)"
  trap 'rm -rf "$files"' EXIT
  mkdir "$files/PICO-REX"
  # picocalc-sim's access point lets any network name and password join.
  echo '{"wifi_ssid":"PicoCalc-Sim","wifi_pass":"picocalc"}' >"$files/PICO-REX/CONFIG.JSN"
  if [[ -f "$ROOT_DIR/poc/rime-ice/rime.bin" ]]; then
    cp "$ROOT_DIR/poc/rime-ice/rime.bin" "$files/PICO-REX/RIME.BIN"
  fi
  # 4 GB (sparse) for the 32 KB clusters of a real card. With 1 KB clusters, each read of the
  # 34 MB dictionary follows thousands of FAT entries, and each Pinyin letter takes up to half a second.
  "$MKCARD" "$CARD.new" -s 4096 "$files"
  mv "$CARD.new" "$CARD"
  rm -rf "$files"
fi

# The firmware keeps nothing in flash, so each run starts from the UF2 alone.
exec "$SIM" --board pico2_w --flash none --card "$CARD" --symbols "$ELF" \
  ${SIM_ARGS[@]+"${SIM_ARGS[@]}"} "$ROOT_DIR/pico-rex.uf2"
