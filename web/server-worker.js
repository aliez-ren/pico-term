// The far end of the emulated PicoCalc's network: a Linux PC in v86, and a Rex server for its shells.
"use strict";
importScripts("libv86.js", "vt.js", "demo-server.js");

const TTYS = 8; // hvc0 to hvc7: package.nix gives v86 that many

async function load(url) {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return r.arrayBuffer();
}

// The PC. Its shells are on numbered terminals, and ctl.sh on the serial port starts them.
class Linux {
  constructor({ wasm, bios, vgaBios, kernel, initrd }) {
    this.output = this.exited = () => {};
    this.infos = new Map();
    this.paused = false;
    this.ready = new Promise((r) => { this.isReady = r; });
    this.pc = new V86({
      wasm_fn: async (imports) => (await WebAssembly.instantiate(wasm, imports)).instance.exports,
      bios: { buffer: bios }, vga_bios: { buffer: vgaBios }, bzimage: { buffer: kernel }, initrd: { buffer: initrd },
      cmdline: "tsc=reliable console=ttyS0 quiet",
      memory_size: 128 << 20, vga_memory_size: 2 << 20, virtio_console: true,
      disable_speaker: true, disable_keyboard: true, disable_mouse: true, autostart: true,
    });
    for (let i = 0; i < TTYS; i++) this.pc.add_listener(`virtio-console${i}-output-bytes`, (b) => this.output(i, Uint8Array.from(b)));
    let line = "";
    this.pc.add_listener("serial0-output-byte", (b) => {
      const c = String.fromCharCode(b);
      if (c !== "\n") line += c;
      if (c === "\n") { this.reply(line.replace("\r", "")); line = ""; }
    });
  }

  control(line) { this.pc.serial0_send(line + "\n"); }

  reply(line) {
    if (line === "@ready") return this.isReady();
    const m = /^@(exit|info) (\d)(?: (\d+) (\S+) (.*))?$/.exec(line);
    if (!m) return;
    if (m[1] === "exit") this.exited(+m[2]);
    else {
      this.infos.get(+m[2])?.({ pid: +m[3], name: m[4], cwd: m[5] });
      this.infos.delete(+m[2]);
    }
  }

  open(tty, cols, rows, program = "") { this.ready.then(() => this.control(`open ${tty} ${cols} ${rows} ${program}`)); }
  close(tty) { this.ready.then(() => this.control(`close ${tty}`)); }
  seen(tty, on) { this.ready.then(() => this.control(`seen ${tty} ${on ? 1 : 0}`)); }
  // Not with the console's own resize message: v86 and Linux disagree on which number is first.
  resize(tty, cols, rows) { this.ready.then(() => this.control(`size ${tty} ${cols} ${rows}`)); }
  input(tty, bytes) { this.pc.bus.send(`virtio-console${tty}-input-bytes`, bytes); }

  // What runs in the foreground there, or null if the PC is too busy to say.
  info(tty) {
    return new Promise((resolve) => {
      this.infos.get(tty)?.(null);
      this.infos.set(tty, resolve);
      setTimeout(() => resolve(null), 1500);
      this.ready.then(() => this.control(`info ${tty}`));
    });
  }

  pause(on) {
    if (on === this.paused) return;
    this.paused = on;
    if (on) this.pc.stop();
    else this.pc.run();
  }
}

async function main(port) {
  const [wasm, bios, vgaBios, kernel, initrd, vtWasm] = await Promise.all(
    ["v86.wasm", "seabios.bin", "vgabios.bin", "bzImage", "initrd.xz", "ghostty-vt.wasm"].map(load));
  const vt = await Vt.load(vtWasm);
  const linux = new Linux({ wasm, bios, vgaBios, kernel, initrd });
  const server = new DemoServer({
    vt, linux, ttys: TTYS,
    send: (fd, bytes) => port.postMessage({ type: "data", fd, bytes }),
    close: (fd) => port.postMessage({ type: "close", fd }),
  });
  port.onmessage = ({ data: m }) => {
    if (m.type === "open") server.open(m.fd);
    else if (m.type === "data") server.data(m.fd, m.bytes);
    else if (m.type === "taken") server.taken(m.fd, m.total);
    else if (m.type === "close") server.closed(m.fd);
  };
  port.postMessage({ type: "ready" });
}

onmessage = ({ data }) => main(data.port).catch((e) => postMessage({ type: "error", message: String(e.message || e) }));
