#!/usr/bin/env bash
# Runs clippy on every crate. A warning is an error.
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
# Without the tests and with them: some code is only for one of the two.
for tests in "" selftest; do
  echo "Clippy: firmware${tests:+, $tests} ..."
  cargo clippy --quiet -p pico-term-vt -p pico-term-core -p pico-term-image --target "$TARGET" \
    ${tests:+--features "pico-term-core/$tests"} -- -D warnings
  (
    cd firmware
    cargo clippy --quiet --release ${tests:+--features "$tests"} -- -D warnings
  )
done
