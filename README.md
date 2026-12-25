# pico-rex

A bare-metal **Rex** terminal multiplexer client for the **ClockworkPi PicoCalc** powered by **Raspberry Pi Pico 2 W (RP2350)**, using **Wi-Fi only (no Tailscale)** and **`libghostty-vt`**.

## Architecture

- **`crates/pico-rex-vt`** (`#![no_std]`): Safe Rust bindings to `libghostty-vt 1.1.0` (`thumb-freestanding-eabihf`), custom Rust allocator bridge with live/peak memory tracking, incremental `GHOSTSNP` viewport-only snapshot restore, and minimal bare-metal math/strlen shims.
- **`crates/pico-rex-core`** (`#![no_std]` + `alloc`):
  - `rex.control.v1` JSON RPC & `rex.data.terminal.v1` binary handshake codecs
  - Streaming `GHOSTSNP\x01\x00` snapshot assembler
  - Minimal RFC 6455 WebSocket client framing (`ws.rs`)
  - 320×320 zero-framebuffer RGB565 strip renderer using **ChillBitmap 7x7** (13,507 ASCII/CJK glyphs + procedural 4×8 Box/Block/Braille + TUI symbols, native dynamic width for Latin, exact `8×8` for CJK, strict **8 px** row alignment across `80×39` terminal and all UI rows, 5 KB strip buffer)
  - Full-Pinyin (全拼) Chinese IME (`ime.rs`) powered by Rime `rime-ice` (`PRDB` v1): built-in ~967 KiB Flash dictionary (7,706 chars + 24,000 top words) + optional TF-card full `rime.bin` (888,253 words) cached in upper 4 MB PSRAM + persistent user frequency DB (`userdb.bin`), reusing the single 8 px bottom status bar
  - 8 MB PIO PSRAM block store abstraction (lower 4 MB snapshot LRU cache, upper 4 MB IME dictionary page cache)
- **`crates/pico-rex-sim`**: Native macOS ClockworkPi PicoCalc simulator with matte gunmetal chassis, clickable 67-key keyboard (with sticky modifiers & real-time physical keyboard press highlight), `--bare` raw screen mode, `--smoke-test`, and `--demo`.
- **`firmware/`**: Standalone RP2350 Embassy firmware (`embassy-rp`, `cyw43`, `embassy-net`, `sunset`, `embedded-sdmmc`):
  - SPI1 320×320 ILI9488/ST7365P LCD driver (`GP10–GP15`)
  - STM32F103 I2C1 keyboard & backlight driver (`GP6/GP7`, `0x1F`)
  - PIO1 8 MB APS6404L external PSRAM driver (`GP2/GP3/GP20/GP21`)
  - SPI0 FAT32 TF-card driver (`GP16–GP19`, `GP22`) for `/PICO-REX/CONFIG.JSON`, optional `/PICO-REX/ID_ED25519`, `/PICO-REX/RIME.BIN`, and `/PICO-REX/USERDB.BIN`
  - CYW43439 Wi-Fi (`PIO0`, `GP23/GP24/GP25/GP29`) with live AP scanning + DHCPv4 + on-device runtime setup UI (no compile-time credentials)
  - Embedded `#![no_std]` SSH client (`sunset` 0.6.0, Curve25519 + Ed25519 / password) multiplexing `rex __internal dial-stdio` channels (no `--allow-anonymous` or plain HTTP port required), with plain TCP WebSocket fallback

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

# Recommended: connect directly to local Rex Unix socket via `rex __internal dial-stdio`
# (no `--allow-anonymous`, no open TCP port needed!)
cargo run -p pico-rex-sim -- --url local

# Connect to a remote Mac/Linux Rex host over SSH (`ssh ... rex __internal dial-stdio`)
cargo run -p pico-rex-sim -- --url ssh://user@192.168.1.50

# Fallback: plain LAN WebSocket (requires `rex server run --listen http://... --allow-anonymous`)
cargo run -p pico-rex-sim -- --url ws://127.0.0.1:7297
```

Controls in simulator & on PicoCalc:
- **Picker screen**: `↑` / `↓` select row, `←` / `→` collapse/expand tree, `Enter` open pane or toggle fold, **`W`** open Wi-Fi & SSH settings, **`F2–F10`** jump directly to pane, `N` create new shell, `R` refresh tree
- **Wi-Fi & SSH config screen (`W`)**: `↑` / `↓` navigate fields / buttons / scanned AP list, `Enter` edit field / select AP / run `[ Scan Wi-Fi Networks ]` or `[ Save & Connect ]`, `Ctrl+U` clear text while editing, `Esc` cancel edit or return to picker
- **Terminal screen**: type normally, `F1` return to tree picker, **`F2–F10`** switch directly between panes, **`CapsLock` / `Ctrl+Space` / `Shift+Space`** toggle Chinese Pinyin IME (全拼), **`PageUp` (`Shift+↑`)** enter PSRAM scrollback history (`↑`/`↓`/`PgUp`/`PgDn`/`Home`/`End`/`Esc`, automatically passes through to `vim`/`less` in alternate screen)
- **Chinese IME (reuses bottom 8 px status bar)**: `a–z` / `'` type pinyin, `Space` / `1–5` commit candidate, `-`/`=` or `,`/`.` or `↑`/`↓` flip pages, `←`/`→` move highlight, `Enter` commit raw pinyin, `Esc` cancel

### 2b. Full Rime `rime-ice` Dictionary on 32 GB TF Card (Optional)

The firmware embeds a 967 KiB built-in dictionary (~31k words, works with no TF card). To unlock the complete 888,253-word `rime-ice` dictionary + persistent user frequency learning on PicoCalc:

```sh
python3 ./scripts/build-rime-dict.py --only full
# Copy poc/rime-ice/rime.bin to your FAT32 TF card at:
#   /PICO-REX/RIME.BIN
```

User phrase frequency is automatically saved to `/PICO-REX/USERDB.BIN` on the TF card (and `~/.config/pico-rex/userdb.bin` in the macOS simulator).

### 3. Build RP2350 `.uf2` Firmware for PicoCalc (Pico 2 W)

No compile-time environment variables are required—Wi-Fi and Rex SSH settings are configured directly on the device and saved to the TF card.

```sh
./scripts/build-uf2.sh
```

Hold **BOOTSEL** on the Pico 2 W, plug in USB, and copy `pico-rex.uf2` to the `RP2350` mass-storage drive (or flash with `picotool load -f pico-rex.uf2`).

### 4. On-Device Wi-Fi & SSH Configuration

- On first boot (or whenever Wi-Fi/SSH connection fails), PicoCalc automatically opens the **Wi-Fi & SSH Configuration** screen. You can also press **`W`** at any time on the tree picker list to reconfigure.
- Use **`[ Scan Wi-Fi Networks ]`** to scan nearby APs with CYW43439, select an SSID, enter the Wi-Fi password and your Rex host (`192.168.1.50` or `192.168.1.50:2222` for SSH, or `ws://192.168.1.50:7297` for plain LAN WebSocket), then select **`[ Save & Connect ]`**.
- Settings are persisted on the FAT32 TF card at `/PICO-REX/CONFIG.JSON` (and `~/.config/pico-rex/config.json` in the macOS simulator).
- For key-based SSH authentication (instead of SSH password), copy your OpenSSH Ed25519 private key to `/PICO-REX/ID_ED25519` on the TF card.
