// Runs the emulator at the speed of a real PicoCalc. Its connections end in server-worker.js.
"use strict";
importScripts("picocalc-sim-web.js");

const NET_OPEN = 0, NET_DATA = 1, NET_CLOSE = 2;
const DEMO_PORT = 7297;
const LOOPBACK = 0x7f000001; // 10.0.2.2 to the firmware

async function load(url) {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  const body = url.endsWith(".gz") ? r.body.pipeThrough(new DecompressionStream("gzip")) : r.body;
  return new Uint8Array(await new Response(body).arrayBuffer());
}

async function main(port) {
  // The firmware connects to the server soon after it starts, so the server has to be there.
  const serverReady = new Promise((r) => { port.onmessage = r; });
  const [firmware, card] = await Promise.all([...["firmware.uf2.gz", "card.img.gz"].map(load), serverReady]);
  // The emulator uses the fd of a closed connection again, so the server gets an id instead.
  const byId = new Map(), byFd = new Map();
  let nextId = 1;
  const sim = await createSim({
    print: (s) => console.log(s),
    printErr: (s) => console.log(s),
    netServes: (ip, port) => ip === LOOPBACK && port === DEMO_PORT,
    onNet(what, fd, _port, bytes) {
      if (what === NET_OPEN) {
        const c = { id: nextId++, fd, arrived: 0, taken: 0 };
        byId.set(c.id, c);
        byFd.set(fd, c);
        port.postMessage({ type: "open", fd: c.id });
        return;
      }
      const c = byFd.get(fd);
      if (what === NET_DATA && c) port.postMessage({ type: "data", fd: c.id, bytes });
      else if (what === NET_CLOSE) {
        sim._web_net_eof(fd);
        if (!c) return;
        byId.delete(c.id);
        byFd.delete(fd);
        port.postMessage({ type: "close", fd: c.id });
      }
    },
  });
  port.onmessage = ({ data: m }) => {
    const c = byId.get(m.fd);
    if (!c) return;
    if (m.type === "close") return sim._web_net_eof(c.fd);
    const p = sim._malloc(m.bytes.length);
    sim.HEAPU8.set(m.bytes, p);
    sim._web_net_push(c.fd, p, m.bytes.length);
    sim._free(p);
    c.arrived += m.bytes.length;
  };
  sim.FS.writeFile("/firmware.uf2", firmware);
  sim.FS.writeFile("/card.img", card);
  if (!sim._web_start()) throw new Error("the emulator did not start");

  self.onmessage = ({ data }) => sim._web_key(data.key, data.down);
  postMessage({ type: "ready" });

  // A zero setTimeout waits 4 ms once nested; a message does not, and still lets keys in.
  const again = new MessageChannel();
  again.port1.onmessage = step;
  let host0 = performance.now(), emu0 = 0, now = 0;
  let frameAt = 0, speedAt = host0, speedEmu = 0;
  function step() {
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
        port.postMessage({ type: "taken", fd: c.id, total });
      }
      const p = sim._web_frame();
      if (p) {
        const pixels = sim.HEAPU8.slice(p, p + 320 * 320 * 4).buffer;
        postMessage({ type: "frame", pixels }, [pixels]);
      }
    }
    if (host - speedAt >= 1000) {
      postMessage({ type: "status", speed: (now - speedEmu) / 1000 / (host - speedAt), caps: !!sim._web_caps_lock() });
      speedAt = host;
      speedEmu = now;
    }
    if (behind > 2) again.port2.postMessage(0);
    else setTimeout(step, 2);
  }
  step();
}

self.onmessage = ({ data }) => main(data.port).catch((e) => postMessage({ type: "error", message: String(e.message || e) }));
