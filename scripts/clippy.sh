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

# `-D warnings` is only for our own crates. This is for those in firmware/vendor too, which
# clippy does not check, but the compiler does.
export CARGO_BUILD_WARNINGS=deny

cd "$ROOT_DIR"
echo "Clippy: picocalc-chassis ..."
cargo clippy --quiet -p picocalc-chassis --all-targets -- -D warnings
for font in chill7 boutique9; do
  # Without the tests and with them: some code is only for one of the two.
  for tests in "" selftest; do
    echo "Clippy: firmware, $font${tests:+, $tests} ..."
    cargo clippy --quiet -p pico-rex-vt -p pico-rex-core --target "$TARGET" --no-default-features \
      --features "pico-rex-core/font-$font${tests:+,pico-rex-core/$tests}" -- -D warnings
    (
      cd firmware
      cargo clippy --quiet --release --no-default-features --features "font-$font${tests:+,$tests}" -- -D warnings
    )
  done
done
