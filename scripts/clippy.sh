#!/usr/bin/env bash
# Runs clippy on every crate, the firmware's with each font. A warning is an error.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET=thumbv8m.main-none-eabihf

if [[ $# -gt 0 ]]; then
  echo "Usage: $0"
  [[ "$1" == -h || "$1" == --help ]]
  exit
fi

# The firmware needs both to build. The build scripts update them.
[[ -f "$ROOT_DIR/poc/cyw43-firmware/nvram_rp2040.txt" ]] || "$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
[[ -e "$ROOT_DIR/firmware/vendor/tailfeather" ]] || "$ROOT_DIR/scripts/link-tailfeather.sh"

# Shows the output only if it fails: tailfeather, which is not ours to fix, has a warning.
clippy() {
  local out
  out="$(cargo clippy --quiet --color "$COLOR" "$@" -- -D warnings 2>&1)" || {
    echo "$out" >&2
    exit 1
  }
}
COLOR=never
[[ ! -t 2 ]] || COLOR=always

cd "$ROOT_DIR"
echo "Clippy: picocalc-chassis ..."
clippy -p picocalc-chassis --all-targets
for font in chill7 boutique9; do
  # Without the tests and with them: some code is only for one of the two.
  for tests in "" selftest; do
    echo "Clippy: firmware, $font${tests:+, $tests} ..."
    clippy -p pico-rex-vt -p pico-rex-core --target "$TARGET" --no-default-features \
      --features "pico-rex-core/font-$font${tests:+,pico-rex-core/$tests}"
    (
      cd firmware
      clippy --release --no-default-features --features "font-$font${tests:+,$tests}"
    )
  done
done
