// The server's side of each terminal: libghostty-vt as WebAssembly, which keeps the screen and the
// scrollback, answers the programs' queries, and makes the snapshots that clients start from.
"use strict";
(function (root) {
  const OPT = { WRITE_PTY: 2, FOREGROUND: 12, BACKGROUND: 13, CURSOR: 14, PALETTE: 15, SCROLLBACK_MAX_BYTES: 28,
    DESKTOP_NOTIFICATION: 30, CONTINUATION_MAX_BYTES: 32 };
  const DATA = { ACTIVE_SCREEN: 6, PALETTE_DEFAULT: 25 };
  const FORMATTER = { EMIT: 1, UNWRAP: 2, TRIM: 3, EXTRAS: 5 };
  const FORMAT_VT = 1;

  const check = (r) => { if (r) throw new Error(`libghostty-vt: ${r}`); };

  // Function tables take only functions of WebAssembly, so a module passes the calls on.
  function trampoline(fn, params) {
    const bytes = [0, 97, 115, 109, 1, 0, 0, 0, 1, 4 + params, 1, 0x60, params, ...Array(params).fill(0x7f), 0,
      2, 7, 1, 1, 101, 1, 102, 0, 0, 7, 5, 1, 1, 102, 0, 0];
    return new WebAssembly.Instance(new WebAssembly.Module(Uint8Array.from(bytes)), { e: { f: fn } }).exports.f;
  }

  class Vt {
    static async load(wasm) {
      const vt = new Vt();
      vt.x = (await WebAssembly.instantiate(wasm, {})).instance.exports;
      vt.terminals = new Map();
      const add = (fn, params) => {
        const table = vt.x.__indirect_function_table;
        table.set(table.grow(1), trampoline(fn, params));
        return table.length - 1;
      };
      vt.onWrite = add((t, _, p, n) => vt.terminals.get(t)?.reply(vt.bytes(p, n)), 4);
      vt.onNotify = add((t, _, p) => {
        const text = (at) => new TextDecoder().decode(vt.bytes(vt.view.getUint32(p + at, true), vt.view.getUint32(p + at + 4, true)));
        vt.terminals.get(t)?.notify(text(0), text(8));
      }, 3);
      return vt;
    }

    get view() { return new DataView(this.x.memory.buffer); }
    bytes(p, n) { return new Uint8Array(this.x.memory.buffer, p, n).slice(); }

    // Calls fn with the address of a copy of data.
    with(data, fn) {
      const p = this.x.ghostty_wasm_alloc(data.length);
      new Uint8Array(this.x.memory.buffer, p, data.length).set(data);
      try { return fn(p); } finally { this.x.ghostty_wasm_free(p, data.length); }
    }

    u32(value, fn) { return this.with(new Uint8Array(Uint32Array.of(value).buffer), fn); }

    // The buffer that make(ptrOut, lenOut) allocates.
    take(make) {
      return this.with(new Uint8Array(8), (p) => {
        check(make(p, p + 4));
        const at = this.view.getUint32(p, true), n = this.view.getUint32(p + 4, true);
        const out = this.bytes(at, n);
        this.x.ghostty_free(0, at, n);
        return out;
      });
    }

    handle(make) {
      return this.u32(0, (p) => { check(make(p)); return this.view.getUint32(p, true); });
    }
  }

  class VtTerminal {
    constructor(vt, cols, rows, { reply, notify }) {
      Object.assign(this, { vt, reply, notify });
      this.t = vt.handle((p) => vt.x.ghostty_terminal_new(0, p, cols, rows));
      vt.terminals.set(this.t, this);
      check(vt.x.ghostty_terminal_set(this.t, OPT.WRITE_PTY, vt.onWrite));
      check(vt.x.ghostty_terminal_set(this.t, OPT.DESKTOP_NOTIFICATION, vt.onNotify));
      vt.u32(1 << 20, (p) => check(vt.x.ghostty_terminal_set(this.t, OPT.SCROLLBACK_MAX_BYTES, p)));
      // For snapshots taken in the middle of an escape sequence or a character.
      vt.u32(1 << 16, (p) => check(vt.x.ghostty_terminal_set(this.t, OPT.CONTINUATION_MAX_BYTES, p)));
    }

    free() {
      this.vt.terminals.delete(this.t);
      this.vt.x.ghostty_terminal_free(this.t);
    }

    write(data) { if (data.length) this.vt.with(data, (p) => this.vt.x.ghostty_terminal_vt_write(this.t, p, data.length)); }
    resize(cols, rows, w, h) { check(this.vt.x.ghostty_terminal_resize(this.t, cols, rows, w, h)); }

    // Colors as in the terminal.set_theme call: "#rrggbb", and "index=#rrggbb" in the palette.
    theme({ foreground, background, cursor, palette }) {
      const { x } = this.vt;
      const rgb = (s) => [1, 3, 5].map((i) => parseInt(s.slice(i, i + 2), 16));
      for (const [opt, color] of [[OPT.FOREGROUND, foreground], [OPT.BACKGROUND, background], [OPT.CURSOR, cursor]])
        this.vt.with(Uint8Array.from(rgb(color)), (p) => check(x.ghostty_terminal_set(this.t, opt, p)));
      this.vt.with(new Uint8Array(768), (p) => {
        check(x.ghostty_terminal_get(this.t, DATA.PALETTE_DEFAULT, p));
        const all = new Uint8Array(x.memory.buffer, p, 768);
        for (const entry of palette) {
          const [i, color] = entry.split("=");
          all.set(rgb(color), i * 3);
        }
        check(x.ghostty_terminal_set(this.t, OPT.PALETTE, p));
      });
    }

    get alternate() {
      return this.vt.u32(0, (p) => { check(this.vt.x.ghostty_terminal_get(this.t, DATA.ACTIVE_SCREEN, p)); return this.vt.view.getUint32(p, true) === 1; });
    }

    snapshot() { return this.vt.take((p, n) => this.vt.x.ghostty_snapshot_encode_alloc(this.t, 0, p, n)); }

    // Scrollback and screen as text with colors.
    history() {
      const { vt } = this, { x } = vt;
      const f = vt.handle((p) => x.ghostty_formatter_terminal_new(0, p, this.t));
      try {
        vt.u32(FORMAT_VT, (p) => check(x.ghostty_formatter_set(f, FORMATTER.EMIT, p)));
        vt.u32(1, (p) => check(x.ghostty_formatter_set(f, FORMATTER.TRIM, p)));
        vt.u32(0, (p) => check(x.ghostty_formatter_set(f, FORMATTER.EXTRAS, p)));
        return vt.take((p, n) => x.ghostty_formatter_format_alloc(f, 0, p, n));
      } finally { x.ghostty_formatter_free(f); }
    }
  }

  Object.assign(root, { Vt, VtTerminal });
})(globalThis);
