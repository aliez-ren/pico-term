// A Rex server for the demo, inside the page: rex.control.v1 and rex.data.terminal.v1 over
// WebSocket, over the byte streams of the emulated TCP connections. Its shells run on the PC of
// server-worker.js, and vt.js keeps their screens.
"use strict";
(function (root) {
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  const TERMINAL = "com.superlogical.terminal";

  const concat = (a, b) => {
    const out = new Uint8Array(a.length + b.length);
    out.set(a);
    out.set(b, a.length);
    return out;
  };

  function frame(opcode, payload) {
    const n = payload.length;
    const head = n < 126 ? [0x80 | opcode, n] : n < 65536
      ? [0x80 | opcode, 126, n >> 8, n & 255]
      : [0x80 | opcode, 127, 0, 0, 0, 0, (n >>> 24) & 255, (n >> 16) & 255, (n >> 8) & 255, n & 255];
    return concat(Uint8Array.from(head), payload);
  }

  // Bytes on their way to a client before the PC has to wait for it, and before it may go on.
  const HIGH_WATER = 4 * 1024, LOW_WATER = 1024;

  class DemoServer {
    // send(fd, bytes) and close(fd) go to the emulated connection.
    constructor({ vt, linux, ttys, send, close }) {
      Object.assign(this, { vt, linux, ttys, closeRaw: close });
      this.sendRaw = (fd, bytes) => {
        const c = this.conns.get(fd);
        if (c) c.sent += bytes.length;
        send(fd, bytes);
      };
      linux.output = (tty, bytes) => this.output(tty, bytes);
      linux.exited = (tty) => { const b = this.blockOn(tty); if (b) this.remove(b); };
      this.conns = new Map();
      this.blocks = new Map();
      this.sessions = [];
      this.created = 0;
      this.tickets = new Map();
      this.blobs = new Map();
      this.next = 1;
      this.seq = 1;
      this.addSession("demo", [["shell", ["shell"]], ["show", ["rex", "rain", "donut", "stars"]]]);
    }

    id(kind) { return `${kind}:${(this.next++).toString(16).padStart(8, "0")}`; }

    // windows: [label, [pane, ...]]. A pane is a shell, or starts with the program of its name.
    addSession(label, windows) {
      const session = { id: this.id("session"), label, windows: [] };
      for (const [title, panes] of windows) {
        const blocks = panes.map((name) => this.addBlock(session, name));
        session.windows.push({ id: this.id("window"), title, blocks });
      }
      this.sessions.push(session);
      return session;
    }

    addBlock(session, title) {
      const id = this.id("block");
      const tty = Array.from({ length: this.ttys }, (_, i) => i).find((i) => !this.blockOn(i));
      const block = { id, session, title, tty };
      block.term = new VtTerminal(this.vt, 80, 39, {
        reply: (bytes) => this.linux.input(tty, bytes),
        notify: (title, body) => this.notify(block, title, body),
      });
      this.blocks.set(id, block);
      this.linux.open(tty, 80, 39, title === "shell" ? "" : title);
      return id;
    }

    blockOn(tty) { return [...this.blocks.values()].find((b) => b.tty === tty); }

    // A shell exited: its pane goes, with the window and the session if that was the last one. The client
    // learns it from the end of the data stream, and an event has it read the sessions again.
    remove({ id: block, session, term, gone }) {
      this.blocks.delete(block);
      term.free();
      for (const w of session.windows) w.blocks = w.blocks.filter((b) => b !== block);
      session.windows = session.windows.filter((w) => w.blocks.length);
      if (!session.windows.length) this.sessions = this.sessions.filter((s) => s !== session);
      for (const c of [...this.conns.values()]) {
        if (c.block !== block) continue;
        this.sendRaw(c.fd, frame(8, Uint8Array.of(1000 >> 8, 1000 & 255)));
        this.closeRaw(c.fd);
        this.conns.delete(c.fd);
      }
      this.pace();
      this.event({ type: "session_event", payload: { session_id: session.id, event: { type: "block_removed", payload: { block_id: block } } } });
      gone?.();
    }

    event(payload) {
      for (const c of this.conns.values()) if (c.kind === "control") this.json(c, { type: "event", seq: this.seq++, payload });
    }

    // Halves of halves: four panes are two by two.
    layout(id, blocks, across) {
      if (blocks.length === 1) return { block_id: blocks[0] };
      const half = Math.ceil(blocks.length / 2);
      return { split: { split_id: `${id}:${blocks[0]}`, direction: across ? "horizontal" : "vertical",
        before: this.layout(id, blocks.slice(0, half), !across), after: this.layout(id, blocks.slice(half), !across) } };
    }

    view(s) {
      return { view: {
        session_id: s.id, label: s.label, active_window_id: s.windows[0].id,
        windows: s.windows.map((w) => ({
          window_id: w.id, label: w.title, focused_block_id: w.blocks[0],
          layers: [{ layer_id: `${w.id}:layer`, kind: "tiled", layout: this.layout(w.id, w.blocks, true),
            blocks: w.blocks.map((id) => ({ block_id: id, creator_name: TERMINAL, flavor: `${TERMINAL}.shell`, title: this.blocks.get(id).title })) }],
        })),
      } };
    }

    open(fd) { this.conns.set(fd, { fd, buf: new Uint8Array(0), kind: null, block: null, sent: 0, taken: 0 }); }
    closed(fd) { this.conns.delete(fd); this.pace(); this.watch(); }

    // Tells the PC which terminals a client shows.
    watch() {
      for (const b of this.blocks.values()) {
        const seen = [...this.conns.values()].some((c) => c.block === b.id);
        if (seen !== !!b.seen) this.linux.seen(b.tty, b.seen = seen);
      }
    }

    // The client has read total bytes of the connection so far.
    taken(fd, total) {
      const c = this.conns.get(fd);
      if (c) c.taken = total;
      this.pace();
    }

    // The PC prints much faster than the PicoCalc can show it.
    pace() {
      const behind = Math.max(0, ...[...this.conns.values()].map((c) => c.sent - c.taken));
      if (behind > HIGH_WATER) this.linux.pause(true);
      else if (behind < LOW_WATER) this.linux.pause(false);
    }

    data(fd, bytes) {
      const c = this.conns.get(fd);
      if (!c) return;
      c.buf = concat(c.buf, bytes);
      if (!c.kind && !this.upgrade(c)) return;
      while (this.frame(c));
    }

    // The firmware checks only the status line, so there is no Sec-WebSocket-Accept to work out.
    upgrade(c) {
      const text = dec.decode(c.buf);
      const end = text.indexOf("\r\n\r\n");
      if (end < 0) return false;
      c.kind = text.startsWith("GET /api/data") ? "data" : "control";
      c.buf = c.buf.slice(end + 4);
      const protocol = /^sec-websocket-protocol: *(.*)$/im.exec(text.slice(0, end))?.[1].trim() ?? "";
      this.sendRaw(c.fd, enc.encode("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n" +
        `Connection: Upgrade\r\nSec-WebSocket-Protocol: ${protocol}\r\n\r\n`));
      return true;
    }

    frame(c) {
      const b = c.buf;
      if (b.length < 6) return false;
      let n = b[1] & 127, at = 2;
      if (n === 126) { n = (b[2] << 8) | b[3]; at = 4; }
      else if (n === 127) { if (b.length < 14) return false; n = new DataView(b.buffer, b.byteOffset).getUint32(6); at = 10; }
      if (b.length < at + 4 + n) return false;
      const payload = b.slice(at + 4, at + 4 + n).map((v, i) => v ^ b[at + (i & 3)]);
      const op = b[0] & 15;
      c.buf = b.slice(at + 4 + n);
      if (op === 8) { this.sendRaw(c.fd, frame(8, payload)); this.closeRaw(c.fd); this.conns.delete(c.fd); this.watch(); return false; }
      if (op === 9) this.sendRaw(c.fd, frame(10, payload));
      else if (op === 1) this.control(c, JSON.parse(dec.decode(payload)));
      else if (op === 2) this.hello(c, payload);
      return true;
    }

    json(c, value) { this.sendRaw(c.fd, frame(1, enc.encode(JSON.stringify(value)))); }

    async control(c, msg) {
      if (msg.type === "hello") {
        return this.json(c, { type: "welcome", protocol: "rex.control.v1", api_revision: 31,
          limits: { max_message_bytes: 1 << 20 }, client: { id: this.id("client"), reconnect_token: "demo", resumed: false } });
      }
      if (msg.type !== "request") return;
      const method = msg.method.replace(`${TERMINAL}.`, "terminal.");
      let payload, error;
      try { payload = await this.call(method, msg.payload || {}); }
      catch (e) { error = { code: "demo_error", message: String(e.message), status: 400 }; }
      if (this.conns.has(c.fd)) this.json(c, error ? { type: "response", id: msg.id, seq: this.seq++, error }
        : { type: "response", id: msg.id, seq: this.seq++, payload: payload ?? {} });
    }

    async call(method, p) {
      const block = p.block_id && this.blocks.get(p.block_id);
      const args = p.args || {};
      if (method.startsWith("terminal.") && !block) throw new Error("no such block");
      switch (method) {
      case "session.list": return { sessions: this.sessions.map((s) => ({ session_id: s.id, label: s.label })) };
      case "session.attach": {
        const s = this.sessions.find((x) => x.id === p.session_id);
        if (!s) throw new Error("no such session");
        return this.view(s);
      }
      case "session.create": {
        this.makeRoom();
        return { session_id: this.addSession(`shell ${++this.created}`, [["shell", ["shell"]]]).id };
      }
      case "session.new_window": {
        const s = this.sessions.find((x) => x.id === p.session_id);
        if (!s) throw new Error("no such session");
        this.makeRoom();
        const window = { id: this.id("window"), title: "shell", blocks: [this.addBlock(s, "shell")] };
        s.windows.push(window);
        return { window_id: window.id };
      }
      case "block.close": {
        if (!block) throw new Error("no such block");
        const gone = new Promise((resolve) => { block.gone = resolve; });
        this.linux.pause(false); // it cannot end while it is stopped
        this.linux.close(block.tty);
        await gone;
        return {};
      }
      case "client.list": return { clients: [] };
      case "data.connect": {
        if (!block) throw new Error("no such block");
        const raw = Uint8Array.from({ length: 16 }, () => Math.floor(Math.random() * 256));
        const ticket = btoa(String.fromCharCode(...raw)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
        this.tickets.set(raw.join(), p.block_id);
        return { ticket, expires_in_ms: 30000 };
      }
      case "terminal.title": return { title: "" };
      case "terminal.process": {
        const info = await this.linux.info(block.tty);
        return info ? { foreground: info, home: "/root" } : {};
      }
      case "terminal.modes": return { screen: block.term.alternate ? "alternate" : "primary" };
      case "terminal.resize":
        block.term.resize(args.columns, args.rows, args.cell_width_px, args.cell_height_px);
        this.linux.resize(block.tty, args.columns, args.rows);
        return {};
      case "terminal.set_theme": block.term.theme(args); return {};
      case "terminal.write":
        this.linux.input(block.tty, enc.encode(args.data));
        this.linux.pause(false); // Ctrl+C has to stop a flood now, not once the client has read it all
        return {};
      case "terminal.format": {
        const bytes = block.term.history();
        if (bytes.length <= args.max_bytes) return { content: dec.decode(bytes), eof: true };
        this.blobs.clear();
        this.blobs.set(this.next, bytes);
        return { content: this.cut(bytes, 0, args.max_bytes), eof: false, id: this.next++, total: bytes.length };
      }
      case "terminal.blob_read": {
        const bytes = this.blobs.get(args.id);
        if (!bytes) throw new Error("no such blob");
        const data = this.cut(bytes, args.offset, args.max_bytes);
        return { data, eof: args.offset + args.max_bytes >= bytes.length, total: bytes.length };
      }
      default: return {}; // bootstrap, own_block, disown_block and client.perform
      }
    }

    makeRoom() {
      if (this.blocks.size >= this.ttys) throw new Error(`the demo stops at ${this.ttys} terminals`);
    }

    // Text from a byte range that does not end inside a character.
    cut(bytes, from, max) {
      let end = Math.min(bytes.length, from + max);
      while (end > from && end < bytes.length && (bytes[end] & 0xc0) === 0x80) end--;
      return dec.decode(bytes.subarray(from, end));
    }

    hello(c, p) {
      const block = p[0] === 1 && this.tickets.get(p.slice(1, 17).join());
      if (!this.blocks.has(block)) return this.sendRaw(c.fd, frame(2, Uint8Array.of(0x82, 1)));
      this.tickets.delete(p.slice(1, 17).join());
      const welcome = new Uint8Array(32);
      welcome[0] = 0x81;
      welcome.set(p.slice(1, 17), 1);
      new DataView(welcome.buffer).setUint32(20, 30000, true);
      welcome[24] = 1;
      this.sendRaw(c.fd, frame(2, welcome));
      c.block = block;
      this.watch();
      this.stream(c, this.blocks.get(block).term.snapshot());
    }

    stream(c, bytes) {
      for (let i = 0; i < bytes.length; i += 4096) this.sendRaw(c.fd, frame(2, bytes.subarray(i, i + 4096)));
    }

    output(tty, bytes) {
      const block = this.blockOn(tty);
      if (!block) return;
      block.term.write(bytes);
      for (const c of this.conns.values()) if (c.block === block.id) this.stream(c, bytes);
      this.pace();
    }

    notify(block, title, body) {
      this.event({ type: "session_event", payload: { session_id: block.session.id, event: { type: "block_event",
        payload: { block_id: block.id, name: "desktop_notification", payload: { title, body } } } } });
    }
  }

  root.DemoServer = DemoServer;
})(globalThis);
