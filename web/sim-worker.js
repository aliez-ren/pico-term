// Runs the emulator at the speed of a real PicoCalc, or as close to it as this computer gets. Its
// TCP connections and the files of its SD card are the page's business.
"use strict";
importScripts("picocalc-sim-web.js");

const NET_DATA = 0, NET_CLOSE = 1; // As in frontend/web.c
const IMAGE = "/card.img", FOLDER = "PICOTERM";
const KEPT = ["CONFIG.JSN", "USERDB.BIN"]; // What the firmware writes

async function load(url) {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return new Uint8Array(await new Response(r.body.pipeThrough(new DecompressionStream("gzip"))).arrayBuffer());
}

// files: what is on the SD card, by name.
async function main(files) {
  // The emulator uses the fd of a closed connection again, so the page gets an id instead.
  const byId = new Map(), byFd = new Map();
  let nextId = 1;
  const sim = await createSim({
    print: (s) => console.log(s),
    printErr: (s) => console.log(s),
    onNetOpen(fd, ip, port) {
      const c = { id: nextId++, fd, arrived: 0, taken: 0 };
      byId.set(c.id, c);
      byFd.set(fd, c);
      postMessage({ type: "open", id: c.id, ip: [24, 16, 8, 0].map((n) => (ip >>> n) & 255).join("."), port });
    },
    onNet(what, fd, bytes) {
      const c = byFd.get(fd);
      if (!c) return;
      if (what === NET_DATA) postMessage({ type: "data", id: c.id, bytes }, [bytes.buffer]);
      else if (what === NET_CLOSE) {
        sim._web_net_eof(fd);
        byId.delete(c.id);
        byFd.delete(fd);
        postMessage({ type: "close", id: c.id });
      }
    },
  });
  const withBytes = (bytes, call) => {
    const p = sim._malloc(bytes.length);
    sim.HEAPU8.set(bytes, p);
    try { return call(p); } finally { sim._free(p); }
  };
  const text = (s) => new TextEncoder().encode(`${s}\0`);

  sim.FS.mkdir("/card");
  sim.FS.mkdir(`/card/${FOLDER}`);
  for (const [name, bytes] of Object.entries(files)) sim.FS.writeFile(`/card/${FOLDER}/${name}`, bytes);
  if (!withBytes(text(IMAGE), (image) => withBytes(text("/card"), (folder) => sim._web_card_make(image, folder)))) {
    throw new Error("the SD card could not be made");
  }
  sim.FS.writeFile("/firmware.uf2", await load("firmware.uf2.gz"));
  if (!sim._web_start()) throw new Error("the emulator did not start");

  // While it is paused, no time goes by for the firmware, so nothing in it times out.
  let paused = false;
  let host0 = performance.now(), emu0 = 0, now = 0;
  // A zero setTimeout waits 4 ms once nested; a message does not, and still lets keys in.
  const again = new MessageChannel();
  again.port1.onmessage = step;
  self.onmessage = ({ data: m }) => {
    if (m.type === "key") return sim._web_key(m.key, m.down);
    if (m.type === "pause") {
      paused = m.on;
      if (!paused) { host0 = performance.now(); emu0 = now; again.port2.postMessage(0); }
      return;
    }
    const c = byId.get(m.id);
    if (!c) return;
    if (m.type === "opened") sim._web_net_opened(c.fd);
    else if (m.type === "failed") sim._web_net_failed(c.fd);
    else if (m.type === "end") sim._web_net_eof(c.fd);
    else if (m.type === "data") {
      withBytes(m.bytes, (p) => sim._web_net_push(c.fd, p, m.bytes.length));
      c.arrived += m.bytes.length;
    }
  };
  postMessage({ type: "ready" });

  // The firmware writes a file in several steps, so one counts only when it is the same twice.
  const same = (a, b) => a && b && a.length === b.length && a.every((v, i) => v === b[i]);
  const seen = {};
  setInterval(() => {
    for (const name of KEPT) {
      // It may have been paused while it writes. The page can tell for the settings alone.
      if (paused && name !== "CONFIG.JSN") continue;
      const read = withBytes(text(IMAGE), (image) => withBytes(text(`/${FOLDER}/${name}`), (from) =>
        withBytes(text("/read"), (to) => sim._web_card_read(image, from, to))));
      const now = read ? sim.FS.readFile("/read") : null;
      if (now?.length && same(now, seen[name]) && !same(now, files[name])) {
        files[name] = now;
        postMessage({ type: "file", name, bytes: now });
      }
      seen[name] = now;
    }
  }, 500);

  let frameAt = 0, speedAt = host0, speedEmu = 0;
  function step() {
    if (paused) return;
    let host = performance.now();
    now = sim._web_run(emu0 + (host - host0) * 1000, 12);
    host = performance.now();
    const behind = (host - host0) - (now - emu0) / 1000;
    if (behind > 100) { host0 = host; emu0 = now; }
    if (host - frameAt >= 16) {
      frameAt = host;
      for (const c of byId.values()) {
        const total = c.arrived - sim._web_net_pending(c.fd);
        if (c.taken === total) continue;
        c.taken = total;
        postMessage({ type: "taken", id: c.id, total });
      }
      const p = sim._web_frame();
      if (p) {
        const pixels = sim.HEAPU8.slice(p, p + 320 * 320 * 4).buffer;
        postMessage({ type: "frame", pixels }, [pixels]);
      }
    }
    if (host - speedAt >= 1000) {
      postMessage({ type: "speed", speed: (now - speedEmu) / 1000 / (host - speedAt), caps: !!sim._web_caps_lock() });
      speedAt = host;
      speedEmu = now;
    }
    if (behind > 2) again.port2.postMessage(0);
    else setTimeout(step, 2);
  }
  step();
}

// Keys that are pressed before it runs are lost.
self.onmessage = ({ data }) => data.files && main(data.files).catch((e) => postMessage({ type: "error", message: String(e.message || e) }));
