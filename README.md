# pico-rex

A bare-metal **Rex** terminal multiplexer client for the **ClockworkPi PicoCalc** powered by **Raspberry Pi Pico 2 W (RP2350)**, using **Wi-Fi**, directly or through **Tailscale**, and **`libghostty-vt`**.

## Architecture

- **`crates/pico-rex-vt`** (`#![no_std]`): Safe Rust bindings to `libghostty-vt 1.1.0` (`thumb-freestanding-eabihf`), custom Rust allocator bridge with live/peak memory tracking, incremental `GHOSTSNP` viewport-only snapshot restore, and minimal bare-metal math/strlen shims.
- **`crates/pico-rex-core`** (`#![no_std]` + `alloc`):
  - `rex.control.v1` JSON RPC & `rex.data.terminal.v1` binary handshake codecs
  - Streaming `GHOSTSNP\x01\x00` snapshot assembler
  - Minimal RFC 6455 WebSocket client framing (`ws.rs`)
  - One interface (`backend.rs`) to two kinds of server: Rex (`rex.rs`) and herdr-core (`herdr.rs`)
  - 320×320 zero-framebuffer RGB565 strip renderer on a strict half-width / full-width grid, with the monospaced [Fusion Pixel Font](https://github.com/TakWolf/fusion-pixel-font) in two sizes (`F` on the picker screen switches):
    - **8 px**, the default: 28,348 characters, `4×8` cells, `8×8` CJK, **`80×39`** terminal
    - **10 px**: 25,142 characters, `5×10` cells, `10×10` CJK, **`64×31`** terminal
    - Both are built into the firmware (576 KB, made by `scripts/build-fonts.py`). The font has box drawing, blocks, arrows and other symbols only two cells wide, but programs give them one in a terminal: there they are drawn in full if a blank follows, and otherwise `font.rs` has its own for one cell, or a box if there is none. It also draws what the font lacks, such as Powerline and Nerd Font icons
  - Full-Pinyin (全拼) Chinese IME (`ime.rs`) powered by Rime `rime-ice` (`PRDB` v1): built-in ~967 KiB Flash dictionary (7,706 chars + 24,000 top words) + optional TF-card full `rime.bin` (888,253 words) cached in upper 4 MB PSRAM + persistent user frequency DB (`userdb.bin`), reusing the single bottom status bar
  - 8 MB PIO PSRAM block store abstraction (0–2 MB oversized snapshot pages, 2–3 MB live output held back during requests, 3–4 MB scrollback history, 4–8 MB IME dictionary page cache)
- **`crates/picocalc-chassis`**: The PicoCalc's case and clickable 67-key keyboard (sticky modifiers, highlighting of keys that are down), traced from the official product render. A static library with a C API, drawn around the emulator's LCD.
- **Emulator**: [picocalc-sim](https://github.com/sg/picocalc-sim) (MIT), pinned by `flake.nix` and patched with `patches/picocalc-sim/`. It runs the real `pico-rex.uf2` instruction by instruction on an emulated RP2350: both cores, 520 KB SRAM, PIO, DMA, PSRAM, TF card, keyboard controller, LCD, and CYW43439.
- **`firmware/`**: Standalone RP2350 Embassy firmware (`embassy-rp`, `cyw43`, `embassy-net`, `sunset`, `embedded-sdmmc`):
  - SPI1 320×320 ILI9488/ST7365P LCD driver (`GP10–GP15`)
  - STM32F103 I2C1 keyboard & backlight driver (`GP6/GP7`, `0x1F`)
  - PIO1 8 MB APS6404L external PSRAM driver (`GP2/GP3/GP20/GP21`)
  - SPI0 FAT32 TF-card driver (`GP16–GP19`, `GP22`) for `/PICO-REX/CONFIG.JSN`, optional `/PICO-REX/SSH.KEY`, `/PICO-REX/RIME.BIN`, and `/PICO-REX/USERDB.BIN`
  - CYW43439 Wi-Fi (`PIO0`, `GP23/GP24/GP25/GP29`) with live AP scanning + DHCPv4 + on-device runtime setup UI (no compile-time credentials)
  - Embedded `#![no_std]` SSH client (`sunset` 0.6.0, Curve25519 + Ed25519 / password) multiplexing `rex __internal dial-stdio` channels (no `--allow-anonymous` or plain HTTP port required), with plain TCP WebSocket fallback; for herdr-core, one `hc connect` channel
  - Tailscale ([tailfeather](https://github.com/no-std-rs/tailfeather), pinned by `flake.nix` and patched with `patches/tailfeather/`): WireGuard directly to a device or over a relay, 85 KiB of heap while it is on

## Quick Start

### 1. Enter Nix DevShell & Fetch Dependencies

```sh
nix develop   # the first time, this also builds libghostty-vt for the RP2350
./scripts/fetch-cyw43-firmware.sh
```

`flake.nix` pins libghostty-vt and applies `patches/libghostty-vt/`. See [Changing the patches](#7-changing-the-patches).

### 2. Run the Firmware in the Emulator

```sh
# Builds the emulator (`nix build .#picocalc-sim`) and the firmware, then opens the window
./scripts/sim.sh

./scripts/sim.sh --no-build        # run the last pico-rex.uf2
./scripts/sim.sh --scale 1.5       # smaller window
./scripts/sim.sh --screen-only     # the LCD alone
./scripts/sim.sh --gdb 3333        # GDB server; the Debug menu has a debugger and profiler too
./scripts/sim.sh --headless --script keys.txt   # scripted keys and screenshots, no window
```

- **TF card**: `poc/sd.img`, created on the first run with Wi-Fi configured and, if you built it, the full Rime dictionary. It keeps your settings between runs; `--new-card` starts over.
- **Network**: the emulated PicoCalc reaches this computer's `127.0.0.1` at **`10.0.2.2`**, and other machines at their usual addresses. To use Rex on this Mac, turn on *System Settings → General → Sharing → Remote Login*, then add a server (`C`) with host `10.0.2.2`.
- **Changing the emulator**: see [Changing the patches](#7-changing-the-patches).
- **What it does not show**: radio range and interference, real SD card and Wi-Fi timing, and power problems still need the device.

Controls:
- **Picker screen (`Server -> Session -> Tab -> Split -> Pane`)**: `↑` / `↓` select row, `←` / `→` collapse/expand tree, `Enter` open pane / switch saved server / toggle fold, **`W`** open Wi-Fi config, **`C`** open Rex server config (with alias & saved server list), **`F2–F10`** jump directly to pane, `N` create new shell, `R` refresh tree, `T` switch between the dark and light theme, **`F`** switch between the 8 px and 10 px font
- **Wi-Fi config screen (`W`)**: `↑` / `↓` navigate SSID/Pass, `[ Save & Connect Wi-Fi ]`, `[ Scan Wi-Fi Networks ]`, and scanned AP list; `Enter` edit / select AP / connect; `Ctrl+U` clear text; `Esc` cancel or return
- **Rex server config screen (`C`)**: `↑` / `↓` navigate `Alias`, `Host` (`IP[:port]` / `ws://IP:port`), `SSH User`, `SSH Pass`, `Server` (`←` / `→` / `Enter` switch between `Rex` and `herdr-core`), `[ Save & Connect ]`, `[ + New Server ]`, `[ Tailscale ]`, and saved servers (`Enter` connect, `E` edit, `D` delete); `Esc` cancel or return
- **Terminal screen**: type normally, `F1` return to tree picker, **`F2–F10`** switch directly between panes, **`CapsLock` / `Ctrl+Space` / `Shift+Space`** toggle Chinese Pinyin IME (全拼), **`PageUp` (`Shift+↑`)** enter PSRAM scrollback history (`↑`/`↓`/`PgUp`/`PgDn`/`Home`/`End`/`Esc`, automatically passes through to `vim`/`less` in alternate screen)
- **Chinese IME (reuses bottom status bar)**: `a–z` / `'` type pinyin, `Space` / `1–5` commit candidate, `-`/`=` or `,`/`.` or `↑`/`↓` flip pages, `←`/`→` move highlight, `Enter` commit raw pinyin, `Esc` cancel

### 2a. Run the Firmware on a Web Page

```sh
nix develop -c ./scripts/build-web.sh      # x86_64 Linux only; makes dist/
python3 -m http.server -d dist 8000
```

`dist/` is static files, for any web server and any folder on it. The emulator runs in a Web Worker, and so does the server that the firmware connects to: `web/demo-server.js` speaks the Rex protocol for the shells of a small Linux (`web/linux/`) on the PC emulator [v86](https://github.com/copy/v86). Nothing leaves the browser, and that Linux has no network.

`.github/workflows/pages.yml` puts the page on GitHub Pages on each push to `main`, after *Settings → Pages → Source* is set to *GitHub Actions*.

### 2b. Full Rime `rime-ice` Dictionary on 32 GB TF Card (Optional)

The firmware embeds a 967 KiB built-in dictionary (~31k words, works with no TF card). To unlock the complete 888,253-word `rime-ice` dictionary + persistent user frequency learning on PicoCalc:

```sh
python3 ./scripts/build-rime-dict.py --only full
# Copy poc/rime-ice/rime.bin to your FAT32 TF card at:
#   /PICO-REX/RIME.BIN
```

User phrase frequency is automatically saved to `/PICO-REX/USERDB.BIN` on the TF card.

### 3. Build RP2350 `.uf2` Firmware for PicoCalc (Pico 2 W)

No compile-time credential environment variables are required—Wi-Fi and Rex server settings are configured directly on the device and saved to the TF card.

```sh
./scripts/build-uf2.sh
```

Hold **BOOTSEL** on the Pico 2 W, plug in USB, and copy `pico-rex.uf2` to the `RP2350` mass-storage drive (or flash with `picotool load -f pico-rex.uf2`).

### 4. On-Device Wi-Fi (`W`) & Rex Server (`C`) Configuration

- **Wi-Fi (`W`)**: On first boot (or if Wi-Fi fails), PicoCalc opens the **Wi-Fi Configuration** screen. Press **`W`** on the homepage tree at any time to scan nearby APs (`[ Scan Wi-Fi Networks ]`) and join another network.
- **Rex Server (`C`)**: Press **`C`** on the homepage tree (or automatically when no server is configured yet) to add/edit Rex servers with a custom **Alias**, `Host` (`192.168.1.50` / `192.168.1.50:2222` for SSH, or `ws://192.168.1.50:7297` for plain LAN WebSocket), `SSH User`, and `SSH Pass`. Saved servers appear as top-level nodes (`◆` / `◇`) in the homepage tree.
- **herdr-core**: Set `Server` to `herdr-core` to use the terminals of [herdr-core](https://github.com/herdrdev/herdr-core) instead of Rex. It needs SSH (`ws://` is for Rex only) and `hc` on the server, in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` or the `PATH` of SSH commands. The tree groups the terminals by machine, `N` starts a shell, and a program that reports it is blocked, done or failed shows up as a notification.
  - When another client gives the open terminal its own size, the screen here is garbled until you press a key, which takes the size back.
  - `Home` goes back up to 4096 lines, fewer if they take more than 992 KiB.
- **Tailscale (`C`, then `[ Tailscale ]`)**: Turn it on and scan the QR code with a phone to add the PicoCalc to your network. `Enter` on a device fills in a new server with its address; servers at `100.64.0.0/10` are reached through Tailscale, all others as before.
  - The PicoCalc only makes connections. It asks for the list of devices when it starts, when you refresh, and when a server does not answer; in between, Tailscale shows it as offline.
  - After a start, the first connection takes about 12 seconds longer than on the local network.
  - The login is kept, unencrypted, in `/PICO-REX/TS0.KEY` and `TS1.KEY` on the TF card. Without a card it is gone when the power is.
  - Devices need an IPv4 address, and names (MagicDNS) do not work as `Host`.
- Settings are persisted on the FAT32 TF card at `/PICO-REX/CONFIG.JSN` (strict FAT 8.3 short filename), immediately after Wi-Fi connects and whenever a server profile is saved.
- For key-based SSH authentication (instead of SSH password), copy your OpenSSH Ed25519 private key to `/PICO-REX/SSH.KEY` on the TF card.

### 4a. After a Crash

After a panic, a memory fault or a stack overflow, the PicoCalc starts again and shows what happened until you press a key. A panic comes with its place in the source. For a fault, look its addresses up in the ELF file of the same build:

```sh
llvm-addr2line -fiCe firmware/target/thumbv8m.main-none-eabihf/release/pico-rex-fw 0x10012345
```

The report is only in memory, so take a picture of it before you switch the power off. If it crashes again before you have pressed a key, it stops there.

### 5. Running the Tests

```sh
./scripts/test.sh
cargo test          # crates/picocalc-chassis, the only crate for the computer
```

Everything else is built only for the RP2350, so `test.sh` builds the tests as firmware (`firmware/src/bin/selftest.rs`) and runs them in the emulator, on the same libghostty-vt, heap and PSRAM driver as the real thing. Each `tests` module lists its tests in `TESTS` or `BOARD_TESTS`; one missing from the list does not compile.

`./scripts/clippy.sh` runs clippy on all crates, with `clippy::pedantic` and no warnings allowed. The devShell sets Git up to run it before each commit that changes Rust (`.githooks/pre-commit`); `git commit --no-verify` skips it. The lints that are off are in `Cargo.toml` and `firmware/Cargo.toml`, with the reasons.

### 6. Testing Tailscale

```sh
./scripts/test-tailscale/run.sh                 # lists the scenarios
./scripts/test-tailscale/run.sh login five      # results in poc/tailscale/
```

Runs the firmware in the emulator against [Headscale](https://github.com/juanfont/headscale), two relays and an official Tailscale client with a Rex server behind it, all on this computer. It needs the `rex` command, reads the QR code from the screen, and measures the heap and the stack.

### 7. Changing the Patches

`nix build .#picocalc-sim`, `.#libghostty-vt` and `.#tailfeather` build the pinned sources with every patch in `patches/<name>/`, in order. To work on the sources, unpack them in a shell of their own:

```sh
mkdir -p poc/edit && cd poc/edit
nix develop ../..#picocalc-sim          # or ../..#libghostty-vt, ../..#tailfeather
runPhase unpackPhase                    # enters the sources
git init -q && git add -Af . && git commit -qm upstream
runPhase patchPhase && git add -A && git commit -qm patches
# Edit, then `git diff` shows what to add to the patches.
```

For the emulator, `runPhase configurePhase` once and `runPhase buildPhase` after each edit build it in `build/`. From the root of this repository, `PICOCALC_SIM_BUILD=poc/edit/source/build ./scripts/sim.sh` runs that build.

For tailfeather, `TAILFEATHER=poc/edit/source ./scripts/build-uf2.sh` builds with those sources. The build scripts link them, or the pinned ones, to `firmware/vendor/tailfeather`; before the first `cargo build` of your own, run `./scripts/link-tailfeather.sh`.

Nix sees only files that Git tracks, so `git add` a new patch before building.

## License

GPL-3.0-only (`LICENSE`), as the built-in Pinyin dictionary is made from [rime-ice](https://github.com/iDvel/rime-ice), which is GPL-3.0. The files in `firmware/vendor/`, the fonts in `crates/pico-rex-core/assets/` and the CYW43439 firmware have licenses of their own; `web/licenses.txt` lists what the demo page is made of.
