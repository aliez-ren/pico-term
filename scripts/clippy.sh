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

# The firmware needs it to build. The build scripts update it.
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
  cargo clippy --quiet -p pico-term-vt -p pico-term-core --target "$TARGET" \
    ${tests:+--features "pico-term-core/$tests"} -- -D warnings
  (
    cd firmware
    # Only the tests have a heap, so the firmware itself does not build with their feature.
    cargo clippy --quiet --release ${tests:+--bin "$tests" --features "$tests"} -- -D warnings
  )
done
echo "Clippy: firmware, lcd-120mhz ..."
(cd firmware && cargo clippy --quiet --release --features lcd-120mhz -- -D warnings)
