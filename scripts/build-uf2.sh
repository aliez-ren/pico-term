#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_UF2="$ROOT_DIR/pico-term.uf2"
features=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      echo "Usage: $0 [--lcd-120mhz] [output.uf2]"
      echo "  --lcd-120mhz: 60 frames per second, with a faster clock than the RP2350 is made for"
      exit 0
      ;;
    --lcd-120mhz)
      features=(--features lcd-120mhz)
      shift
      ;;
    -*)
      echo "Unknown option $1" >&2
      exit 2
      ;;
    *)
      OUT_UF2="$1"
      shift
      ;;
  esac
done

# Memory budgets in bytes. The linker only fails once nothing is left, not even for the stack.
FLASH_MAX=$((4096 * 1024)) # all of it; the linker also limits the code and the assets, see memory.x
STATIC_MAX=$((120 * 1024)) # SRAM besides all else in check_memory
STACK_MIN=$((41 * 1024)) # Core 0; the deepest calls can take 37 KiB, see also scripts/test-tailscale/run.sh

# The stack has the SRAM below .data (see flip-link), and overflowing it is a fault.
check_memory() {
  local flash terminals connections tasks lists stack static size failed=0
  flash=$(llvm-size -A "$1" | awk '$3 >= 268435456 && $3 < 536870912 { n += $2 } END { print n + 0 }')
  terminals=0
  for size in $(llvm-nm -S "$1" | awk '$4 ~ /6memory(11PAGE_MEMORY|13OBJECT_MEMORY)$/ { print $2 }'); do
    terminals=$((terminals + 16#$size))
  done
  ((terminals)) || { echo "Where is the memory of the terminals?" >&2; return 1; }
  tasks=0
  for size in $(llvm-nm -S "$1" | awk '$4 ~ /4room5ALONE$|5stage.*6MEMORY$/ { print $2 }'); do
    tasks=$((tasks + 16#$size))
  done
  lists=$((16#$(llvm-nm -S "$1" | awk '$4 ~ /4tree5LISTS$/ { print $2 }')))
  connections=0
  for size in $(llvm-nm -S "$1" | awk '$4 ~ /4room(7BUFFERS|17TAILSCALE_BUFFERS)$|11SERVER_POOL$|server_worker_task4POOL$|9tailscale3TCP$/ { print $2 }'); do
    connections=$((connections + 16#$size))
  done
  stack=$(($(llvm-size -A "$1" | awk '$1 == ".data" { print $3 }') - 0x20000000))
  static=$((512 * 1024 - terminals - connections - tasks - lists - stack))
  echo "Memory: flash $flash (max $FLASH_MAX), terminals $terminals, connections $connections, tasks $tasks, lists $lists, static $static (max $STATIC_MAX), stack $stack (min $STACK_MIN)"
  if ((flash > FLASH_MAX)); then echo "Over the flash budget" >&2; failed=1; fi
  if ((static > STATIC_MAX)); then echo "Over the static memory budget" >&2; failed=1; fi
  if ((stack < STACK_MIN)); then echo "Too little stack left" >&2; failed=1; fi
  return $failed
}

# While firmware/src/update.rs overwrites the flash, or flash.rs changes how it is read, they may only
# call what is in RAM (0x2...), or what they have a pointer to, in ROM. Neither may they have an address
# in the flash, nor get there by a thunk. Those in psram.rs may not wait for it.
check_update() {
  local name code
  for name in write_flash ram_give_up ram_load ram_show ram_window ram_pixels ram_lcd ram_psram_ask ram_psram_read ram_psram_write \
    ram_psram_write_long set_read_mode; do
    code="$(llvm-objdump -d --no-show-raw-insn --disassemble-symbols="$name" "$1")"
    if ! grep -qE '^2[0-9a-f]{7} <' <<<"$code" ||
      grep -iE 'thunk|panic|0x10[0-3][0-9a-f]{5}\b|movt.*#0x10[0-3][0-9a-f]\b|\.word.*0x10[0-3]' <<<"$code"; then
      echo "$name needs the flash" >&2
      return 1
    fi
  done
}

"$ROOT_DIR/scripts/link-tailfeather.sh"

(
  cd "$ROOT_DIR/firmware"
  echo "Building RP2350 firmware ..."
  PICO_TERM_BUILD="${PICO_TERM_BUILD:-$(git describe --always --exclude '*' --dirty=+)}" \
    cargo build --release ${features[@]+"${features[@]}"}
  ELF="target/thumbv8m.main-none-eabihf/release/pico-term-fw"
  check_memory "$ELF"
  check_update "$ELF"
  picotool uf2 convert -t elf "$ELF" "$OUT_UF2" --family rp2350-arm-s
  picotool info -a "$OUT_UF2"
)

echo "Built UF2 firmware: $OUT_UF2"
