# pico-term

A bare-metal **Rex** terminal multiplexer client for the **ClockworkPi PicoCalc** powered by **Raspberry Pi Pico 2 W (RP2350)**, using **Wi-Fi**, directly or through **Tailscale**, and **`libghostty-vt`**.

## Architecture

- **`crates/pico-term-vt`** (`#![no_std]`): Safe Rust bindings to `libghostty-vt 1.1.0` (`thumb-freestanding-eabihf`), 109 KiB of memory that is only for terminals and always enough (`memory.rs`: five pages of one size, four of which hold a screen), `GHOSTSNP` snapshot restore without the history, and minimal bare-metal math/strlen shims.
- **`crates/pico-term-core`** (`#![no_std]` + `alloc`):
  - The app (`app.rs`, with a module for each thing that it shows in `app/`): the list of panes, the open pane, and the pages for settings. It knows the hardware and the servers only through the trait `PlatformHal` (`app/hal.rs`), which the firmware and the tests implement
  - `rex.control.v1` JSON RPC & `rex.data.terminal.v1` binary handshake codecs (`protocol.rs`), a JSON reader that needs no memory besides the message (`json.rs`), the list of servers, sessions and panes (`tree.rs`), whose 20 KiB of memory have room for 64 panes (`panes.rs`), and what servers tell about them (`events.rs`)
  - `GHOSTSNP\x01\x00` snapshots (`snapshot_stream.rs`), which go to the PSRAM and are cut there to what our screen shows (`snapshot_fit.rs`)
  - Minimal RFC 6455 WebSocket client framing (`ws.rs`)
  - One interface (`backend.rs`) to two kinds of server: Rex (`rex.rs`) and herdr-core (`herdr.rs`)
  - 320×320 zero-framebuffer RGB565 strip renderer (`renderer.rs`), which keeps the cells of the terminal, with colors of 12 bits, and draws only those that change (`renderer/frame.rs`), on a strict half-width / full-width grid, with the monospaced [Fusion Pixel Font](https://github.com/TakWolf/fusion-pixel-font) in two sizes (`F` in the list of panes switches):
    - **8 px**: 28,348 characters, `4×8` cells, `8×8` CJK, **`80×39`** terminal. 13 lines have room for about 500 combinations of colors and attributes. If a program shows more, those get the most similar ones
    - **10 px**, the default: 25,142 characters, `5×10` cells, `10×10` CJK, **`64×31`** terminal
    - Both are built into the firmware (576 KB, made by `scripts/build-fonts.py`). The font has box drawing, blocks, arrows and other symbols only two cells wide, but programs give them one in a terminal: there `font/drawn.rs` has its own for one cell. Box drawing is the middle of the font's glyph. Symbols that it does not have are drawn in full if a blank follows, and are a box otherwise. It also draws what the font lacks, such as Greek letters, Powerline and Nerd Font icons
    - Characters that come in parts, as in file names from macOS (`e` and `´`, Kana and `゛`, Hangul), are put together (`crates/pico-term-vt/src/marks.rs`, with a table that `scripts/build-fonts.py` makes, too). If the font does not have the result, as for Vietnamese, `font/marks.rs` draws the marks on the character: one above it, and one below or through it. On other than Latin letters, marks only show if there is one character for both
  - [Themes](#themes) in the format of Ghostty (`theme.rs`). Those that are built in are read when the firmware compiles, by the same code that reads files on the SD card. The colors of the lists and pages are made of the theme (`UiPalette` in `renderer.rs`), with enough contrast to be read in each of them, which a test checks
  - Input methods (`ime.rs`, with one module for each in `ime/`), which reuse the single bottom status bar and remember what was chosen (`userdb.bin`). Their [dictionaries](#2b-dictionaries) are on the SD card, B+ trees with pages of 1 KiB that are cached in the PSRAM (`ime/dict.rs`):
    - Chinese by full Pinyin (全拼) with the 888,253 words of Rime `rime-ice`
    - The same by Shuangpin (双拼), two keys for each syllable, in the schemes 小鹤, 自然码 and 微软
    - Traditional Chinese, as written in Taiwan, from the same dictionary by Pinyin or Zhuyin (注音). [OpenCC](https://github.com/BYVoid/OpenCC)'s words tell which character it is: 头发 is 頭髮, and 发现 is 發現
    - Simplified Chinese by Wubi 86 (五笔) and Traditional Chinese by Cangjie 5 (倉頡), with the codes of [rime-wubi86-jidian](https://github.com/KyleBing/rime-wubi86-jidian) and [Cangjie5](https://github.com/Jackchows/Cangjie5)
    - Japanese by Latin letters (ローマ字) or with a key for each Kana (かな), with 250,000 words of [Mozc](https://github.com/google/mozc). It converts whole sentences, by what its words and their sequence cost
  - English, Simplified Chinese, Traditional Chinese and Japanese (`i18n.rs`). All that the app says is in `text.rs`: a text without one of them does not compile, and a test checks that the fonts have its characters and that it fits on a line
  - 8 MB PIO PSRAM block store abstraction (`psram.rs`: 0–0.5 MB live output held back during requests, 0.5–1.4 MB messages from the servers, which are read there (`inbox.rs`), 1.4–1.7 MB the terminal screen that is not visible, 1.7–3.4 MB the snapshot of a pane that opens, or the terminals that herdr-core lists while no pane is open, 3.4–4.4 MB scrollback history, 4.4–4.75 MB the tasks that are not in the SRAM while others run (`stage.rs`), 4.75–5.5 MB what arrived over TCP until it is read, 5.5 MB the words that were chosen before (`ime/userdb.rs`), and from there to 8 MB the page cache of the dictionary)
- **`crates/picocalc-chassis`**: The PicoCalc's case and clickable 67-key keyboard and on/off key (sticky modifiers, highlighting of keys that are down), traced from the official product render. A static library with a C API, drawn around the emulator's LCD.
- **Emulator**: [picocalc-sim](https://github.com/sg/picocalc-sim) (MIT), pinned by `flake.nix` and patched with `patches/picocalc-sim/`. It runs the real `pico-term.uf2` instruction by instruction on an emulated RP2350: both cores, 520 KB SRAM, PIO, DMA, PSRAM, SD card, keyboard controller, LCD, and CYW43439.
- **`firmware/`**: Standalone RP2350 Embassy firmware (`embassy-rp`, `cyw43`, `embassy-net`, `sunset`, `embedded-sdmmc`):
  - `main.rs` starts everything, `hal.rs` is the app's `PlatformHal`, `server_pool.rs` keeps the connections to the servers, and `screens.rs` has what is shown outside of the app
  - Core 1 draws the terminal and the history and verifies TLS certificates (`core1.rs`), while Core 0 goes on with the rest. There, the app and the keyboard run in an interrupt, above Wi-Fi, TCP, SSH and Tailscale, so that no handshake holds up a key (`front.rs`, and `shared.rs` for what both sides use). Core 1 has a stack of 10 KiB, too little to feed libghostty-vt
  - SPI1 320×320 ILI9488/ST7365P LCD driver (`GP10–GP15`), sending by DMA
  - STM32F103 I2C1 keyboard & backlight driver (`GP6/GP7`, `0x1F`)
  - PIO1 8 MB APS6404L external PSRAM driver (`GP2-GP5/GP20/GP21`), with four bits per clock and DMA if a check at the start finds that this works, and one bit otherwise. The settings say which: `QSPI` or `SPI`
  - SPI0 FAT32 SD-card driver (`GP16–GP19`, `GP22`) for `/PICOTERM/CONFIG.JSN`, optional `/PICOTERM/SSH.KEY`, `/PICOTERM/*.DIC` for the input methods, `/PICOTERM/THEMES/`, and `/PICOTERM/USERDB.BIN`. It has 25 MHz, or 12 after an error, and a dictionary is written many blocks at a time (`card.rs`), as a card takes about 2 ms for each block that is written alone. Where the pieces of a dictionary are on the card is looked up once (`file_map.rs`), as the file system would go through all of the file before each page
  - CYW43439 Wi-Fi (`PIO0`, `GP23/GP24/GP25/GP29`) with live AP scanning + DHCPv4 + on-device runtime setup UI (no compile-time credentials)
  - Embedded `#![no_std]` SSH client (`sunset` 0.6.0, Curve25519 + Ed25519 / password) multiplexing `rex __internal dial-stdio` channels (no `--allow-anonymous` or plain HTTP port required), with plain TCP WebSocket fallback; for herdr-core, one `hc connect` channel
  - `curve25519-dalek`, which SSH and Tailscale use in two versions, has other field arithmetic (`patches/curve25519-dalek/`): eight full words instead of ten with 25 or 26 bits, in assembly with `umaal`. In the emulator, a key exchange takes a seventh of the time. The tests compare it with slow and simple arithmetic, and check RFC 7748 and RFC 8032
  - Tailscale ([tailfeather](https://github.com/no-std-rs/tailfeather), pinned by `flake.nix` and patched with `patches/tailfeather/`): WireGuard directly to a device or over a relay, with 55 KiB of memory of its own, which is for updates while it is off
  - No heap: there is no allocator, so whatever would allocate does not build, and nothing runs out of memory later. Everything has a place of a fixed size
  - The 4 KiB that the chip has for USB, which nothing uses, are memory for what is only there for a moment (`usb_ram.rs`, and `work.rs` in `pico-term-core`): a line of the history or a page of a dictionary. So the stack has more of the SRAM. No atomics may be there
  - Large tasks take turns in 95 KiB of SRAM and are in the PSRAM meanwhile (`stage.rs`): the connections to the eight servers, the relays of Tailscale, logging in there, and decompression. Those that work at the same time have places next to each other, so that they rarely have to move. What TCP connections have to send stays in the SRAM (`room.rs`), enough for nine connections to servers and three of Tailscale itself. What they receive waits in the PSRAM, up to 64 KiB each, so that much can be on its way from a server that is far away What is moved includes the keys of SSH sessions; they are in the PSRAM until something overwrites them, or the power is off

## Quick Start

### 1. Enter Nix DevShell

```sh
nix develop   # the first time, this also builds libghostty-vt for the RP2350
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

- **SD card**: `poc/sd.img`, created on the first run with Wi-Fi configured and the dictionaries that are in `poc/dicts/`, see [Dictionaries](#2b-dictionaries). It keeps your settings between runs; `--new-card` starts over.
- **Network**: the emulated PicoCalc reaches this computer's `127.0.0.1` at **`10.0.2.2`**, and other machines at their usual addresses. To use Rex on this Mac, turn on *System Settings → General → Sharing → Remote Login*, then add a server (`N`) with the address `10.0.2.2`.
- **Input methods on a Mac**: macOS takes `Ctrl+Space` for itself. Press ``Ctrl+` `` instead, which does the same, here and on the web page. Or click `Ctrl` on the case, and then press `Space`.
- **`ON/OFF`**: a click on it on the case is a short press of that key, and holding it switches off, after which any key switches on again. In a script it is `key power`.
- **Changing the emulator**: see [Changing the patches](#7-changing-the-patches).
- **What it does not show**: radio range and interference, real SD card and Wi-Fi timing, and power problems still need the device.

Controls (`?` in the list of panes shows most of them on the device; the first line of each screen has the most important ones):

- **List of panes**: a tree of servers, sessions and panes. A line joins the panes of the same tab, and the name of the tab is at the right of the first one if somebody gave it one. Without any server, a row adds the first one. In front of a pane is the logo of its agent, or a prompt in a frame for a shell and all other programs. The color of its title tells what the program is doing, if it reports that with [OSC 7501](https://www.superlogical.com/rex/docs/build/program-status): green while it works, yellow when it waits for you, blue when it is done, red after an error, and the color of other text when it is idle. Without a report it is gray. What is folded has a number at the right.

  | Key | |
  | --- | --- |
  | `↑` `↓`, `PgUp` `PgDn` (`Shift+↑` `Shift+↓`), `Home` `End` | Move; the first one comes after the last |
  | `Enter` | Open the pane, connect the server, fold or unfold |
  | `←` `→` | Fold and unfold |
  | **`F1`** | Back to the last pane |
  | **`F2`** | List of agents |
  | **`F5`** | To the pane that just reported something or whose agent waits for you, or else back and forth between the last two panes |
  | **`F6–F10`** | Tag the selected pane with that key, or untag it if it has that one. Each pane has one key at most, and the tags are kept on the SD card |
  | `/` | Find a pane by its name, tab, session or server, with the input methods of `Ctrl+Space` too |
  | `N` | Something new in what is selected: a session on a server, a tab in a session, or next to a pane another one in the same tab. New servers are made in the settings |
  | `X` | Close the pane or the whole session, after a question |
  | `R` | Read the list again |
  | `S` / `W` | Settings, and the servers / Wi-Fi |
  | `T` / `F` | [Themes](#themes) / 8 px or 10 px font |

  The right of the last line has the network with the strength of its signal, and the battery, whose icon is green while it is charged; in a terminal, the two icons alone. Questions, errors and explanations are at the left of it, and take the place of the rest if they need it.

- **List of agents**: the panes with an agent, by what the agents are doing: waiting for you, error, done, working, idle and unknown. The second line of each says which server, session and tab it is in. `Enter`, `F5–F10`, `X`, `R`, `S`, `W`, `T` and `F` do what they do in the list of panes, `F1` or `Esc` goes to that, and `F2` back to the last pane.

- **Terminal**: type normally, also while the pane is still opening. `Esc`, `F1` or `F2` go back to the list then, if the server takes too long.

  | Key | |
  | --- | --- |
  | **`F1`** / **`F2`** | List of panes / of agents |
  | **`F3`** / **`F4`** | Previous / next pane in the list, all servers included |
  | **`F5`** | To the pane that just reported something or whose agent waits for you, or else back and forth between the last two panes |
  | **`F6–F10`** | Switch to the pane with that tag |
  | `PageUp` (`Shift+↑`) | Scroll back: `↑` `↓` `PgUp` `PgDn` `Home` `End`, `Esc` returns. Programs on the alternate screen, such as `vim` and `less`, get the key instead |
  | **`Ctrl+Space`**, ``Ctrl+` `` | Next input method of those that are on in the settings, and after the last one none: `简` Pinyin, `双` Shuangpin, `五` Wubi, `繁` Pinyin for Traditional Chinese, `注` Zhuyin, `倉` Cangjie, `あ` Japanese, `か` Japanese by Kana |
  | `Alt+F1–F10` | `F1` to `F10` for the program |
  | `Ctrl+Tab` | `Shift+Tab` for the program, as the keyboard has `Home` there |
  | `Shift+Enter`, `Alt+Enter` | New line in programs where `Enter` sends |
  | `Ctrl` or `Alt` with `←` `→` | Move by words |

- **All other pages**: `↑` `↓` move, `Enter` opens, goes to the next field or saves, `←` `→` change a value, `Ctrl+U` clears a field, `Esc` goes back, and `F1` / `F2` go to the list of panes / of agents
- **Standby**: press the `ON/OFF` key briefly to turn the screen and the keys dark, and again to go on. The servers stay connected, and the sounds go on. Nothing is drawn meanwhile, the Wi-Fi saves power, which may delay the news a little, and the other keys do nothing. This needs BIOS 1.4 or later on the keyboard; from 1.6 on, that leaves the screen a faint light. A long press still switches off. With *Lights off after* in the settings, the same happens by itself after 1 to 60 minutes without a key, and then any key turns the screen on again, and does nothing else.
- **Input methods**: *Input methods* in the settings has which ones `Ctrl+Space` goes through, and downloads their [dictionaries](#2b-dictionaries). At first, it is that of the language of the app. If none is on, programs get the key. While something is typed, `←` `→` move to a candidate, `↑` `↓` flip pages, `1–5` choose one, and `Esc` cancels.
  - **Pinyin**: `a–z` and `'` type, `Space` chooses, `-` `=` or `,` `.` flip pages too, and `Enter` takes the letters.
  - **Shuangpin**: the bottom line shows the Pinyin of the keys. With 微软, `;` is a key, too. Words that were chosen by Pinyin come first here as well.
  - **Wubi**: `Space` chooses, and so does a mark, which follows. Four letters choose by themselves if only one word has them, and otherwise the fifth letter takes the first word. The candidates are always in the same order. `z` is not a key.
  - **Cangjie**: as Wubi, but with up to five letters, which the bottom line shows as 日月金木, and only `Space`, a digit or a mark chooses.
  - **Zhuyin**: on the usual keyboard (大千), where digits and marks are symbols, too. `Space` is the first tone, and after a whole syllable it chooses, as `Enter` does. `1–5` choose only after an arrow key. The tones may be left out, and do not narrow down the candidates, as the dictionary has none. `<` and `>` are `，` and `。`.
  - **Japanese**: `Space` goes to the candidates and on to the next one, and `Enter` takes the one that is selected, or the Hiragana before that. Typing on takes it, too. If a candidate is only the start of the sentence, the rest comes next.
  - **Japanese by Kana**: the keys are those of a Japanese keyboard, so digits are Kana and choose only after `Space` or an arrow key. `[` is ゛ and `]` is ゜, after the Kana. What this keyboard has elsewhere: `=` へ, `;` れ, `'` け, `\` む, `` ` `` ろ, and `_` or `|` ー. With `Shift`, `E` ぃ, `Z` っ, `#` ぁ, `$` ぅ, `%` ぇ, `^` ぉ, `&` ゃ, `*` ゅ, `(` ょ, `)` を, and the marks `<` 、 `>` 。 `?` ・ `{` 「 `}` 」 `~` 〜 `!` ！ `@` ？ `:` ：

### 2a. Run the Firmware on a Web Page

<https://aliez-ren.github.io/pico-term/> has the firmware of the last release. `.github/workflows/page.yml` puts it there with each release, and when the page changes. To make the page here:

```sh
nix develop -c ./scripts/build-web.sh      # makes dist/
python3 -m http.server -b 127.0.0.1 -d dist 8000
```

`dist/` is static files, for any web server with HTTPS and any folder on it. The page runs the emulator in a Web Worker, with the same firmware as a PicoCalc, which is on at once. Turn on *Tailscale* on it, and a dialog of the page asks you to sign in. After that the PicoCalc lists your devices: choose one, and type the user and the password. The dialog also comes when it connects to a server that you typed. The time stands still for the PicoCalc until you are signed in, so its connection goes on afterwards. A double click on the screen of the PicoCalc lets it fill the page, and another one brings the keyboard back. Nothing is installed but Tailscale and SSH on that computer, and Tailscale's rules have to let the page reach its port 22.

- **Network**: a browser has neither TCP nor UDP, so the page speaks to Tailscale's servers and relays over WebSockets ([tailfeather](https://github.com/no-std-rs/tailfeather)'s client for browsers, with `patches/tailfeather-web/`). All of it goes over a relay, encrypted from the page to the computer. `web/tailnet.js` hands it the TCP connections of the firmware. That does not log in to Tailscale itself there, as `"web": true` in its `CONFIG.JSN` says, but reads the devices from the page (`firmware/src/tailscale/web.rs`).
- **Dictionaries**: a browser may not read them from GitHub, so the page has them, too, in `dictionaries/`. It puts one on the card and starts the PicoCalc again.
- **What it keeps**: only its own files and the dictionaries that you downloaded, to start without a network, unless you choose *Stay signed in*. Then the Tailscale login and the servers with their passwords are in the browser's `localStorage`, unencrypted. *Sign out* deletes them, but the device `pico-term-web` stays in Tailscale's list until you remove it there. Other pages of the same origin can read `localStorage`, so do not put the page next to some that you do not trust.
- **As an app**: a browser can install it, by *Install* in Chrome or Edge, and *Share* → *Add to Home Screen* on an iPhone or iPad. Then it has a window of its own. On iOS, that does not share the login and the servers with Safari. With a network, the page is always the latest one. Without one, it starts from what `web/service-worker.js` kept, but reaches no computers.
- **What does not work there**: *Update*, and servers outside of your Tailscale network.

`./scripts/test-web/run.sh` runs the page in Chromium against Headscale, with a Rex server and a herdr-core of its own, on this computer.

### 2b. Dictionaries

An input method needs its dictionary on the SD card. Without one, `Enter` on it in *Input methods* in the settings downloads that, and turns it on. The page then says how long that took, and how much of it was for the card. Several methods share one:

| File | For | From |
|---|---|---|
| `PINYIN.DIC` (26 MB, 14 MB to download) | Pinyin, also for Traditional Chinese, Shuangpin, and Zhuyin | [rime-ice](https://github.com/iDvel/rime-ice), [OpenCC](https://github.com/BYVoid/OpenCC) |
| `WUBI.DIC` (1.5 MB, 0.7 MB to download) | Wubi 86 | [rime-wubi86-jidian](https://github.com/KyleBing/rime-wubi86-jidian) |
| `CANGJIE.DIC` (0.2 MB, 0.1 MB to download) | Cangjie 5 | [Cangjie5](https://github.com/Jackchows/Cangjie5) |
| `JAPANESE.DIC` (5.4 MB, 2.4 MB to download) | Japanese, by Latin letters and by Kana | [Mozc](https://github.com/google/mozc) |

They come from the release `dict-1` on GitHub, where the number is that of their format (`firmware/src/update.rs`). The first page of a file is written last, so one that is not complete is none, and it is removed. Without Wi-Fi, copy them to `/PICOTERM/` on a FAT32 card. To make them:

```sh
./scripts/build-ime-dicts.py                    # poc/dicts/*.DIC and *.DIC.gz, with numpy for Japanese
# With a new number if the format changes. The latest release has to stay that of the firmware, for updates.
gh release create dict-1 --latest=false poc/dicts/*.DIC.gz
```

`RIME.BIN` of earlier versions is not used any more. What you chose is saved to `/PICOTERM/USERDB.BIN`.

### 3. Build RP2350 `.uf2` Firmware for PicoCalc (Pico 2 W)

No compile-time credential environment variables are required—Wi-Fi and Rex server settings are configured directly on the device and saved to the SD card.

```sh
./scripts/build-uf2.sh
```

Hold **BOOTSEL** on the Pico 2 W, plug in USB, and copy `pico-term.uf2` to the `RP2350` mass-storage drive (or flash with `picotool load -f pico-term.uf2`).

Or take `pico-term.uf2` from the [releases](https://github.com/aliez-ren/pico-term/releases). Later releases can come over Wi-Fi: see *Update* below. A build of your own always goes over USB, and so does the first version whose *Update* asks GitHub.

### 4. Settings on the Device

- **Language**: The first start asks for it, before Wi-Fi: English, 简体中文, 繁體中文 or 日本語. Later it is in the settings (`S`). Details of SSH and Tailscale errors, such as `SSH[KEX]: bad KEX`, and reports of crashes are always in English.
- **Wi-Fi (`W`)**: On the first start, and when the network cannot be joined, the PicoCalc shows the networks nearby. `Enter` on one asks for its password; those of networks that worked are remembered. `R` scans again. If the network was only out of reach, it tries again every 20 seconds.
- **Servers (`S`, then *Servers*)**: `Enter` connects, `N` adds, `E` edits, and `D` deletes after a question. Without any server, the form for the first one opens by itself:
  - `Address`: `192.168.1.50` or `192.168.1.50:2222` for SSH, or `ws://192.168.1.50:7297` for Rex on the local network without it
  - `User` and `Password`: for SSH. Leave the password empty to use the key on the SD card
  - `Name`: what the list shows
  - The first connection over SSH shows the fingerprint of the server's key and asks whether it is the right one: `Y` trusts it. On the server, `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` shows the same. Until then the server gets neither the user nor the password. Servers from versions that did not ask do so once
  - A server that shows another key later is refused. If you know why it has a new one, delete the server and add it again
  - `Runs`: `Rex` or `herdr-core`. The lists show the dinosaur of Rex or the ram of Herdr in front of the server: green while it is connected, blue while it connects, yellow after an error, and gray otherwise
- **Settings (`S`)**: [theme](#themes), text size, language, light of the screen and the keys, after how many minutes without a key they go off, sound, and the way to all other pages.
- **Update (`S`, then *Update*)**: gets the newest [release](https://github.com/aliez-ren/pico-term/releases) from GitHub over HTTPS, and installs it. It needs no server. It takes `pico-term.uf2.gz`, which is a third of the size of `pico-term.uf2`. If the newest release is what runs, nothing is downloaded.
  - The certificates have to lead to Let's Encrypt's roots, which are built in. Should GitHub change to others, that version has to be flashed over USB.
  - It is read completely into the PSRAM and checked first. Then the screen says which version it is and asks; until you press `Enter` nothing is changed.
  - Only what differs is written, not the fonts as long as they are the same. Below 20 % of battery it has to be plugged in.
  - If the power fails while it writes, nothing starts any more, but nothing is broken either: the Pico shows up as the `RP2350` drive over USB, and takes `pico-term.uf2` as in step 3. The settings are on the SD card.
- **Panes with a long history**: Rex sends all of it when a pane is opened, and new output only after that. Until then the bottom right counts the KB that came, and the screen is read again every second and after each key.
- **Other clients**: When another client gives the open terminal its own size, the screen here is garbled, and the last line says so. Any key takes the size back, and the program does not get that key. It is the same with Rex and herdr-core.
- **herdr-core**: Set `Runs` to `herdr-core` to use the terminals of [herdr-core](https://github.com/herdrdev/herdr-core) instead of Rex. It needs SSH (`ws://` is for Rex only) and `hc` on the server, in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` or the `PATH` of SSH commands. A program that reports it is blocked, done or failed shows up as a notification.
  - It works like Rex: the sessions are the spaces of the [Herdr app](https://github.com/herdrdev/herdr-app), with its tabs and panes. The other machines that the server is connected to (`hc machine add`) are servers in the list as well. `N` starts new tabs and panes in the folder of the selected one, and `X` closes a pane or a session. The app shows and drops them as if it had done that itself.
  - This only reads the app's own document, and labels the terminals that it starts with `herdr.space` and `herdr.tab`. Without the app, sessions are made of these labels alone.
  - `No session` has the terminals that the app does not show, such as those that agents started for themselves.
  - `PageUp` has the last 150 lines at once. For older ones, and for `Home`, the pane is read again from the server, with up to 4096 lines, or as many as fit into 2.75 MiB if they have very many colors.
- **Tailscale (`S`, then *Tailscale*)**: Turn it on and scan the QR code with a phone to add the PicoCalc to your network. `Enter` on a device fills in a new server with its address; servers at `100.64.0.0/10` are reached through Tailscale, all others as before.
  - The PicoCalc only makes connections. It asks for the list of devices soon after it starts, when you refresh, and when a server does not answer; in between, Tailscale shows it as offline.
  - It keeps where the devices of your servers are on the SD card (`TSMAP.BIN`: their keys and addresses, and the relays), so that it connects to them at once the next time, even while Tailscale's own server cannot be reached.
  - Without that file, such as without an SD card, the first connection after a start takes about 12 seconds longer than on the local network.
  - A server that cannot be reached, or whose connection is lost, is tried again after 3 seconds, then less and less often, at last every 5 minutes. `Enter` tries at once. That is not done when it refuses the login or has another key.
  - The login is kept, unencrypted, in `/PICOTERM/TS0.KEY` and `TS1.KEY` on the SD card. Without a card it is gone when the power is.
  - Devices need an IPv4 address, and names (MagicDNS) do not work as `Address`.
- Settings are persisted on the FAT32 SD card at `/PICOTERM/CONFIG.JSN` (strict FAT 8.3 short filename; a card that has only the old `/PICO-REX` folder keeps using it), as soon as Wi-Fi connects and whenever a server or a setting changes.
- For key-based SSH authentication (instead of SSH password), copy your OpenSSH Ed25519 private key to `/PICOTERM/SSH.KEY` on the SD card.

### Themes

`T` in a list, or *Theme* in the settings, shows all themes. Each is shown on the whole page as soon as it is selected, with its 16 colors in its row. `Enter` keeps it, and `Esc` goes back to the one before. The lists, pages and start screen get their colors from the theme, too. A pane gets them when it opens, and other apps on the same pane keep their own.

- **Built in**: Pico Dark (the default) and Pico Light, and 32 from [iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes), which Ghostty has as well: Atom One, Ayu, Catppuccin, Dracula, Everforest, Flexoki, GitHub, Gruvbox, Kanagawa, Monokai Pro, Night Owl, Nightfox, Nord, Rose Pine, Solarized and TokyoNight, most of them both dark and light.
- **Your own**: copy [theme files for Ghostty](https://ghostty.org/docs/features/theme) to `/PICOTERM/THEMES/` on the SD card. The name of the file is that of the theme, with up to 40 bytes, and the first 24 are listed. One with the name of a theme that is built in takes its place.
- Of a file, `palette` (0 to 15), `background`, `foreground`, `cursor-color`, `selection-background` and `selection-foreground` are used, with colors such as `#1e1e2e` or `1e1e2e`. Names of colors, such as `red`, are not known.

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

Everything else is built only for the RP2350, so `test.sh` builds the tests as firmware (`firmware/src/bin/selftest.rs`) and runs them in the emulator, on the same libghostty-vt and PSRAM driver as the real thing. Only the tests have a heap. Each `tests` module lists its tests in `TESTS` or `BOARD_TESTS`; one missing from the list does not compile. The tests run in up to 16 emulators at the same time, each with a part of them, and `test.sh` checks that no test was left out.

`./scripts/fmt.sh` formats all crates (`--check` only looks), and `./scripts/clippy.sh` runs clippy on them, with `clippy::pedantic` and no warnings allowed. The devShell sets Git up to run both before each commit that changes Rust (`.githooks/pre-commit`); `git commit --no-verify` skips them. No lint is off for a whole crate: an exception is an `#[expect(..., reason = "...")]` where it is needed, also for `unsafe`.

### 6. Testing Tailscale

```sh
./scripts/test-tailscale/run.sh                 # lists the scenarios
./scripts/test-tailscale/run.sh login eight     # results in poc/tailscale/
```

Runs the firmware in the emulator against [Headscale](https://github.com/juanfont/headscale), two relays and an official Tailscale client with a Rex server behind it, all on this computer. Those that begin with `far` have a network of their own like that at home: the control server is 200 ms away, 2% of the packets get lost (`LOSS=`), there are as many relays as Tailscale has, and names take a while. `PACKETS=FILE` writes down what is sent then. It needs the `rex` command, reads the QR code from the screen, and measures the stack and how long the app stands still. Several scenarios run at the same time, so all of them take about as long as the longest, `idle`.

### 6a. Testing Both Kinds of Servers

```sh
./scripts/test-servers/run.sh                   # results in poc/servers/
```

Panes should act alike on Rex and on herdr-core. This runs the firmware in the emulator against a server of each, started for the test, and does the same on both: it types, lets another client take the size, scrolls, runs a program that takes the whole screen, and switches the theme. It needs the `rex` and `hc` commands, and does not touch the servers that you use. `panes_are_alike_on_both_kinds_of_servers` in `test.sh` compares more, down to the pixels, but with servers that are made up.

### 6b. Measuring the Speed

```sh
./scripts/test-servers/run.sh speed speed-log speed-cjk speed-few speed-part speed-program
```

`speed` fails if the app stands still for more than 30 ms, during which neither a key nor the screen would get anywhere, if it draws much output less than 57 times a second, or if it takes a tenth less of it per second than it once did. `speed-log` does the same with text without colors, and `speed-cjk` with Chinese. The app draws up to 60 frames per second. The display takes no more than 46 whole screens, but only gets the cells that changed (`renderer/frame.rs`). `speed-few` has a program that changes a few cells in each line, and `speed-part` one that paints a third of the screen. Both want 57, too. `speed-program` paints all of it with many colors, and wants 40. All that needs the functions in `.hot` of `firmware/memory.x` side by side, where they do not push each other out of the cache of the flash. If it gets slower after an update of the compiler or of libghostty-vt, or when one of them has another size, `./scripts/hot-functions/run.sh` finds a new order in a few minutes: it has the emulator write down what it reads from the flash, and tries many orders with that. The scenarios of `test-tailscale` check the first, too, with at most 35 ms. The firmware has nothing in it for that: the emulator notes when it gets to some functions, which `scripts/speed.py` finds by their names, and says so if one is not there any more. All of it is in the emulator's time, which is not quite that of a real PicoCalc.

### 7. Changing the Patches

`nix build .#picocalc-sim`, `.#libghostty-vt`, `.#tailfeather` and, with `patches/tailfeather-web/`, `.#web` build the pinned sources with every patch in `patches/<name>/`, in order. `patches/curve25519-dalek/` has no patches, but the files that take the place of its own, and is a part of `.#tailfeather`. To work on the sources, unpack them in a shell of their own:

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

### 8. Making a Release

```sh
./scripts/release.sh 0.2.0
```

Writes the version into `firmware/Cargo.toml`, commits that and pushes it with the tag `v0.2.0`. `.github/workflows/firmware.yml` then builds it and makes the release, which is what *Update* on the device finds and what the web page runs. Nothing else starts it, but a change to the tools on `main`, which fills the caches.

The workflow builds in a devShell of its own, `ci`, with only what the firmware needs (2 GB). It has two caches: that shell with libghostty-vt (600 MB, `scripts/ci-shell.sh`), and the compiled crates of others (200 MB). Each is found only by exactly what it was made from, so neither collects old files. What the disk holds in the end is in the summary of each run.

## License

GPL-3.0-only (`LICENSE`), as the Pinyin dictionary is made from [rime-ice](https://github.com/iDvel/rime-ice), which is GPL-3.0. The licenses of what the other dictionaries are made from are in `crates/pico-term-core/assets/ime-licenses/`, and that of the themes is in `crates/pico-term-core/assets/theme-licenses/`. The files in `firmware/vendor/`, among them the CYW43439 firmware, and the fonts in `crates/pico-term-core/assets/` have licenses of their own; `web/licenses.txt` lists what the web page is made of.
