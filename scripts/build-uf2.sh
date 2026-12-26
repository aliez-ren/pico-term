#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FONT="chill7"
OUT_UF2=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --font)
      shift
      FONT="${1:?missing font name (chill7 or boutique9)}"
      shift
      ;;
    --font=*)
      FONT="${1#--font=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--font chill7|boutique9] [output.uf2]"
      exit 0
      ;;
    *)
      OUT_UF2="$1"
      shift
      ;;
  esac
done

case "$FONT" in
  chill7|7|chill)
    CARGO_FEAT_ARGS=(--no-default-features --features font-chill7)
    ;;
  boutique9|9|boutique)
    CARGO_FEAT_ARGS=(--no-default-features --features font-boutique9)
    ;;
  *)
    echo "Unknown font '$FONT' (expected: chill7 or boutique9)" >&2
    exit 1
    ;;
esac

OUT_UF2="${OUT_UF2:-$ROOT_DIR/pico-rex.uf2}"

# Memory budgets in bytes. The linker only fails once nothing is left, not even for the stack.
FLASH_MAX=$((3328 * 1024))
STATIC_MAX=$((54 * 1024)) # SRAM besides the heap and the Core 0 stack
STACK_MIN=$((48 * 1024)) # Core 0; see scripts/test-tailscale/run.sh for the deepest use

# The stack has the SRAM below .data (see flip-link), and overflowing it is a fault.
check_memory() {
  local flash heap stack static failed=0
  flash=$(llvm-size -A "$1" | awk '$3 >= 268435456 && $3 < 536870912 { n += $2 } END { print n + 0 }')
  heap=$((16#$(llvm-nm -S "$1" | awk '$4 ~ /4heap6MEMORY$/ { print $2 }')))
  stack=$(($(llvm-size -A "$1" | awk '$1 == ".data" { print $3 }') - 0x20000000))
  static=$((512 * 1024 - heap - stack))
  echo "Memory: flash $flash (max $FLASH_MAX), heap $heap, static $static (max $STATIC_MAX), stack $stack (min $STACK_MIN)"
  if ((flash > FLASH_MAX)); then echo "Over the flash budget" >&2; failed=1; fi
  if ((static > STATIC_MAX)); then echo "Over the static memory budget" >&2; failed=1; fi
  if ((stack < STACK_MIN)); then echo "Too little stack left" >&2; failed=1; fi
  return $failed
}

"$ROOT_DIR/scripts/fetch-cyw43-firmware.sh"
"$ROOT_DIR/scripts/link-tailfeather.sh"

(
  cd "$ROOT_DIR/firmware"
  echo "Building RP2350 firmware with font=$FONT (${CARGO_FEAT_ARGS[*]}) ..."
  cargo build --release "${CARGO_FEAT_ARGS[@]}"
  ELF="target/thumbv8m.main-none-eabihf/release/pico-rex-fw"
  check_memory "$ELF"
  picotool uf2 convert -t elf "$ELF" "$OUT_UF2" --family rp2350-arm-s
  picotool info -a "$OUT_UF2"
)

echo "Built UF2 firmware ($FONT): $OUT_UF2"
