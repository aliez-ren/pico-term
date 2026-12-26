# pico-term

A bare-metal **Rex** terminal multiplexer client for the **ClockworkPi PicoCalc** powered by **Raspberry Pi Pico 2 W (RP2350)**, using **Wi-Fi**, directly or through **Tailscale**, and **`libghostty-vt`**.

## Architecture

- **`crates/pico-term-vt`** (`#![no_std]`): Safe Rust bindings to `libghostty-vt 1.1.0` (`thumb-freestanding-eabihf`), custom Rust allocator bridge with live/peak memory tracking, incremental `GHOSTSNP` viewport-only snapshot restore, and minimal bare-metal math/strlen shims.
- **`crates/pico-term-core`** (`#![no_std]` + `alloc`):
  - `rex.control.v1` JSON RPC & `rex.data.terminal.v1` binary handshake codecs
  - Streaming `GHOSTSNP\x01\x00` snapshot assembler
  - Minimal RFC 6455 WebSocket client framing (`ws.rs`)
  - One interface (`backend.rs`) to two kinds of server: Rex (`rex.rs`) and herdr-core (`herdr.rs`)
  - 320×320 zero-framebuffer RGB565 strip renderer on a strict half-width / full-width grid, with the monospaced [Fusion Pixel Font](https://github.com/TakWolf/fusion-pixel-font) in two sizes (`F` in the list of panes switches):
    - **8 px**, the default: 28,348 characters, `4×8` cells, `8×8` CJK, **`80×39`** terminal
    - **10 px**: 25,142 characters, `5×10` cells, `10×10` CJK, **`64×31`** terminal
    - Both are built into the firmware (576 KB, made by `scripts/build-fonts.py`). The font has box drawing, blocks, arrows and other symbols only two cells wide, but programs give them one in a terminal: there they are drawn in full if a blank follows, and otherwise `font.rs` has its own for one cell, or a box if there is none. It also draws what the font lacks, such as Greek letters, Powerline and Nerd Font icons
  - Full-Pinyin (全拼) Chinese IME (`ime.rs`) powered by Rime `rime-ice` (`PRDB` v1): built-in ~967 KiB Flash dictionary (7,706 chars + 24,000 top words) + optional TF-card full `rime.bin` (888,253 words) cached in upper 4 MB PSRAM + persistent user frequency DB (`userdb.bin`), reusing the single bottom status bar
  - Images of the [Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/) (`images.rs`, and the decoder in `crates/pico-term-image`, which is built for speed): decoded and made smaller while they arrive, so that a full HD PNG takes less than 60 KiB of heap, and kept in PSRAM as RGB565. Private characters stand for them in the cells, so that libghostty scrolls and erases them like text
  - 8 MB PIO PSRAM block store abstraction (0–2 MB oversized snapshot pages while a pane opens, then images in the lower half, 2–3 MB live output held back during requests, 3–4 MB scrollback history, 4–8 MB IME dictionary page cache)
- **`crates/picocalc-chassis`**: The PicoCalc's case and clickable 67-key keyboard (sticky modifiers, highlighting of keys that are down), traced from the official product render. A static library with a C API, drawn around the emulator's LCD.
- **Emulator**: [picocalc-sim](https://github.com/sg/picocalc-sim) (MIT), pinned by `flake.nix` and patched with `patches/picocalc-sim/`. It runs the real `pico-term.uf2` instruction by instruction on an emulated RP2350: both cores, 520 KB SRAM, PIO, DMA, PSRAM, TF card, keyboard controller, LCD, and CYW43439.
- **`firmware/`**: Standalone RP2350 Embassy firmware (`embassy-rp`, `cyw43`, `embassy-net`, `sunset`, `embedded-sdmmc`):
  - SPI1 320×320 ILI9488/ST7365P LCD driver (`GP10–GP15`)
  - STM32F103 I2C1 keyboard & backlight driver (`GP6/GP7`, `0x1F`)
  - PIO1 8 MB APS6404L external PSRAM driver (`GP2/GP3/GP20/GP21`)
  - SPI0 FAT32 TF-card driver (`GP16–GP19`, `GP22`) for `/PICOTERM/CONFIG.JSN`, optional `/PICOTERM/SSH.KEY`, `/PICOTERM/RIME.BIN`, and `/PICOTERM/USERDB.BIN`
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

./scripts/sim.sh --no-build        # run the last pico-term.uf2
./scripts/sim.sh --scale 1.5       # smaller window
./scripts/sim.sh --screen-only     # the LCD alone
./scripts/sim.sh --gdb 3333        # GDB server; the Debug menu has a debugger and profiler too
./scripts/sim.sh --headless --script keys.txt   # scripted keys and screenshots, no window
```

- **TF card**: `poc/sd.img`, created on the first run with Wi-Fi configured and, if you built it, the full Rime dictionary. It keeps your settings between runs; `--new-card` starts over.
- **Network**: the emulated PicoCalc reaches this computer's `127.0.0.1` at **`10.0.2.2`**, and other machines at their usual addresses. To use Rex on this Mac, turn on *System Settings → General → Sharing → Remote Login*, then add a server (`C`, then `N`) with the address `10.0.2.2`.
- **Changing the emulator**: see [Changing the patches](#7-changing-the-patches).
- **What it does not show**: radio range and interference, real SD card and Wi-Fi timing, and power problems still need the device.

Controls (`?` in the list of panes shows them on the device; the last line of each screen has the most important ones):

- **List of panes** (server, session, tab, pane; levels with only one entry are left out):

  | Key | |
  | --- | --- |
  | `↑` `↓`, `PgUp` `PgDn` (`Shift+↑` `Shift+↓`), `Home` `End` | Move |
  | `Enter` | Open the pane, connect the server, fold or unfold |
  | `←` `→` | Fold and unfold |
  | **`F2–F10`** | Open the pane with that key |
  | **`F1`** | Back to the last pane |
  | `Shift+Esc` | To the pane with a notification, or the one before |
  | `/` | Find a pane by its name, session or server |
  | `N` / `X` | New shell in this session, or a new session / close the pane, after a question |
  | `R` | Read the list again |
  | `S` / `C` / `W` | Settings / servers / Wi-Fi |
  | `T` / `F` | Dark or light theme / 8 px or 10 px font |

- **Terminal**: type normally.

  | Key | |
  | --- | --- |
  | **`F1`** | List of panes |
  | **`F2–F10`** | Switch to that pane |
  | **`Shift+Esc`** | To the pane with a notification, or the one before |
  | `PageUp` (`Shift+↑`) | Scroll back: `↑` `↓` `PgUp` `PgDn` `Home` `End`, `Esc` returns. Programs on the alternate screen, such as `vim` and `less`, get the key instead |
  | **`Ctrl+Space`**, `Shift+Space` | Chinese Pinyin IME (全拼) |
  | `Alt+F1–F10` | `F1` to `F10` for the program |
  | `Ctrl+Tab` | `Shift+Tab` for the program, as the keyboard has `Home` there |
  | `Shift+Enter`, `Alt+Enter` | New line in programs where `Enter` sends |
  | `Ctrl` or `Alt` with `←` `→` | Move by words |

- **Images**: programs that use the Kitty graphics protocol, such as `yazi`, show them in the terminal, in PNG (not interlaced) or raw pixels. Those that are larger than the screen are made smaller.
  - There is room for 1 MB of pixels, about five full screens. When it is full, the images that are not on the screen go first.
  - Rex sends all pixels of a pane's images again when it opens, 6 MB for one in full HD, though compressed on the way. Until they are there, images are gray, or left out once you type.
  - Not shown: images in the scrollback, animations, Sixel, and placements by Unicode placeholders or relative to others.

- **All other pages**: `↑` `↓` move, `Enter` opens, goes to the next field or saves, `←` `→` change a value, `Ctrl+U` clears a field, `Esc` goes back
- **Chinese IME (reuses bottom status bar)**: `a–z` / `'` type pinyin, `Space` / `1–5` commit candidate, `-`/`=` or `,`/`.` or `↑`/`↓` flip pages, `←`/`→` move highlight, `Enter` commit raw pinyin, `Esc` cancel

### 2a. Run the Firmware on a Web Page

```sh
nix develop -c ./scripts/build-web.sh      # x86_64 Linux only; makes dist/
python3 -m http.server -d dist 8000
```

`dist/` is static files, for any web server and any folder on it. The emulator runs in a Web Worker, and so does the server that the firmware connects to: `web/demo-server.js` speaks the Rex protocol for the shells of a small Linux (`web/linux/`) on the PC emulator [v86](https://github.com/copy/v86). Nothing leaves the browser, and that Linux has no network.

### 2b. Full Rime `rime-ice` Dictionary on 32 GB TF Card (Optional)

The firmware embeds a 967 KiB built-in dictionary (~31k words, works with no TF card). To unlock the complete 888,253-word `rime-ice` dictionary + persistent user frequency learning on PicoCalc:

```sh
python3 ./scripts/build-rime-dict.py --only full
# Copy poc/rime-ice/rime.bin to your FAT32 TF card at:
#   /PICOTERM/RIME.BIN
```

User phrase frequency is automatically saved to `/PICOTERM/USERDB.BIN` on the TF card.

### 3. Build RP2350 `.uf2` Firmware for PicoCalc (Pico 2 W)

No compile-time credential environment variables are required—Wi-Fi and Rex server settings are configured directly on the device and saved to the TF card.

```sh
./scripts/build-uf2.sh
```

Hold **BOOTSEL** on the Pico 2 W, plug in USB, and copy `pico-term.uf2` to the `RP2350` mass-storage drive (or flash with `picotool load -f pico-term.uf2`).

Later versions can come over Wi-Fi: see *Update* below. The first one with *Update* in its settings has to be flashed over USB.

### 4. Settings on the Device

- **Wi-Fi (`W`)**: On the first start, and when the network cannot be joined, the PicoCalc shows the networks nearby. `Enter` on one asks for its password; those of networks that worked are remembered. `R` scans again. If the network was only out of reach, it tries again every 20 seconds.
- **Servers (`C`)**: `Enter` connects, `N` adds, `E` edits, and `D` deletes after a question. Without any server, the form for the first one opens by itself:
  - `Address`: `192.168.1.50` or `192.168.1.50:2222` for SSH, or `ws://192.168.1.50:7297` for Rex on the local network without it
  - `User` and `Password`: for SSH. Leave the password empty to use the key on the TF card
  - `Name`: what the list shows (`◆` connected, `◇` not)
  - `Runs`: `Rex` or `herdr-core`
- **Settings (`S`)**: theme, text size, light of the screen and the keys, sound, and the way to all other pages.
- **Update (`S`, then *Update*)**: gets a new `pico-term.uf2` from a server that is reached over SSH, and installs it.
  - `File` is in your home folder there, or a whole path. The build leaves it in this repository, so `~/Projects/pico-term/pico-term.uf2` for example.
  - It is read completely into the PSRAM and checked first. Then the screen says which version it is and asks; until you press `Enter` nothing is changed.
  - Only what differs is written, not the fonts and the dictionary as long as they are the same. Below 20 % of battery it has to be plugged in.
  - If the power fails while it writes, nothing starts any more, but nothing is broken either: the Pico shows up as the `RP2350` drive over USB, and takes `pico-term.uf2` as in step 3. The settings are on the TF card.
- **Panes with a long history**: Rex sends all of it when a pane is opened, and new output only after that. Until then the bottom right counts the KB that came, and the screen is read again every second and after each key.
- **herdr-core**: Set `Runs` to `herdr-core` to use the terminals of [herdr-core](https://github.com/herdrdev/herdr-core) instead of Rex. It needs SSH (`ws://` is for Rex only) and `hc` on the server, in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` or the `PATH` of SSH commands. The tree groups the terminals by machine, `N` starts a shell, and a program that reports it is blocked, done or failed shows up as a notification.
  - When another client gives the open terminal its own size, the screen here is garbled until you press a key, which takes the size back.
  - `Home` goes back up to 4096 lines, fewer if they take more than 992 KiB.
- **Tailscale (`S`, then *Tailscale*)**: Turn it on and scan the QR code with a phone to add the PicoCalc to your network. `Enter` on a device fills in a new server with its address; servers at `100.64.0.0/10` are reached through Tailscale, all others as before.
  - The PicoCalc only makes connections. It asks for the list of devices when it starts, when you refresh, and when a server does not answer; in between, Tailscale shows it as offline.
  - After a start, the first connection takes about 12 seconds longer than on the local network.
  - The login is kept, unencrypted, in `/PICOTERM/TS0.KEY` and `TS1.KEY` on the TF card. Without a card it is gone when the power is.
  - Devices need an IPv4 address, and names (MagicDNS) do not work as `Address`.
- Settings are persisted on the FAT32 TF card at `/PICOTERM/CONFIG.JSN` (strict FAT 8.3 short filename; a card that has only the old `/PICO-REX` folder keeps using it), as soon as Wi-Fi connects and whenever a server or a setting changes.
- For key-based SSH authentication (instead of SSH password), copy your OpenSSH Ed25519 private key to `/PICOTERM/SSH.KEY` on the TF card.

### 4a. After a Crash

After a panic, a memory fault or a stack overflow, the PicoCalc starts again and shows what happened until you press a key. A panic comes with its place in the source. For a fault, look its addresses up in the ELF file of the same build:

```sh
llvm-addr2line -fiCe firmware/target/thumbv8m.main-none-eabihf/release/pico-term-fw 0x10012345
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

Runs the firmware in the emulator against [Headscale](https://github.com/juanfont/headscale), two relays and an official Tailscale client with a Rex server behind it, all on this computer. It needs the `rex` command, reads the QR code from the screen, and measures the heap and the stack. Several scenarios run at the same time, so all of them take about as long as the longest, `idle`.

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

GPL-3.0-only (`LICENSE`), as the built-in Pinyin dictionary is made from [rime-ice](https://github.com/iDvel/rime-ice), which is GPL-3.0. The files in `firmware/vendor/`, the fonts in `crates/pico-term-core/assets/` and the CYW43439 firmware have licenses of their own; `web/licenses.txt` lists what the demo page is made of.
