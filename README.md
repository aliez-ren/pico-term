# pico-rex

A bare-metal **Rex** terminal multiplexer client for the **ClockworkPi PicoCalc** powered by **Raspberry Pi Pico 2 W (RP2350)**, using **Wi-Fi only (no Tailscale)** and **`libghostty-vt`**.

## Architecture

- **`crates/pico-rex-vt`** (`#![no_std]`): Safe Rust bindings to `libghostty-vt 1.1.0` (`thumb-freestanding-eabihf`), custom Rust allocator bridge with live/peak memory tracking, incremental `GHOSTSNP` viewport-only snapshot restore, and minimal bare-metal math/strlen shims.
- **`crates/pico-rex-core`** (`#![no_std]` + `alloc`):
  - `rex.control.v1` JSON RPC & `rex.data.terminal.v1` binary handshake codecs
  - Streaming `GHOSTSNP\x01\x00` snapshot assembler
  - Minimal RFC 6455 WebSocket client framing (`ws.rs`)
  - 320×320 zero-framebuffer RGB565 strip renderer using **ChillBitmap 7x7** (13,507 ASCII/CJK glyphs + procedural 4×8 Box/Block/Braille + TUI symbols, native dynamic width for Latin, exact `8×8` for CJK, strict **8 px** row alignment across `80×39` terminal and all UI rows, 5 KB strip buffer)
  - 8 MB PIO PSRAM block store abstraction & LRU snapshot cache
- **`crates/pico-rex-sim`**: Native macOS 320×320 desktop simulator (interactive GUI + `--smoke-test` + `--demo`).
- **`firmware/`**: Standalone RP2350 Embassy firmware (`embassy-rp`, `cyw43`, `embassy-net`):
  - SPI1 320×320 ILI9488/ST7365P LCD driver (`GP10–GP15`)
  - STM32F103 I2C1 keyboard & backlight driver (`GP6/GP7`, `0x1F`)
  - PIO1 8 MB APS6404L external PSRAM driver (`GP2/GP3/GP20/GP21`)
  - CYW43439 Wi-Fi (`PIO0`, `GP23/GP24/GP25/GP29`) + DHCPv4 + TCP WebSocket client

## Quick Start

### 1. Enter Nix DevShell & Fetch/Build Dependencies

```sh
nix develop
./scripts/build-libghostty-vt.sh all
./scripts/fetch-cyw43-firmware.sh
```

### 2. Run the macOS 320×320 Simulator

```sh
# Offline VT demo
cargo run -p pico-rex-sim -- --demo

# Connect to a LAN/local Rex server (started without Tailscale):
#   rex server run --listen http://0.0.0.0:7297 --allow-anonymous
cargo run -p pico-rex-sim -- --url ws://127.0.0.1:7297
```

Controls in simulator & on PicoCalc:
- **Picker screen**: `↑` / `↓` select pane, `Enter` open terminal, `R` refresh list
- **Terminal screen**: type normally, `F1` return to pane picker

### 3. Build RP2350 `.uf2` Firmware for PicoCalc (Pico 2 W)

```sh
PICO_REX_WIFI_SSID="YourWiFi" \
PICO_REX_WIFI_PASS="YourPassword" \
PICO_REX_SERVER="192.168.1.50:7297" \
./scripts/build-uf2.sh
```

Hold **BOOTSEL** on the Pico 2 W, plug in USB, and copy `pico-rex.uf2` to the `RP2350` mass-storage drive (or flash with `picotool load -f pico-rex.uf2`).
