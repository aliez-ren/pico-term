// This page as a device in the user's Tailscale network, and the emulator's way to the others in it.
import init, { TailnetClient, forgetNode } from "./tailnet/tailfeather_web.js";

const HOSTNAME = "pico-term-web";
const RELAYS = "https://controlplane.tailscale.com/derpmap/default";
// Bytes on their way to the firmware before the server has to wait for it.
const HIGH_WATER = 64 * 1024;

// The number of the relay that answers first. Others reach this page through it.
async function nearestRelay() {
  const signal = AbortSignal.timeout(3000);
  try {
    const { Regions } = await (await fetch(RELAYS, { signal })).json();
    return await Promise.any(Object.values(Regions).map(async ({ RegionID, Nodes }) => {
      const { HostName } = Nodes.find((node) => !node.STUNOnly);
      await fetch(`https://${HostName}/derp/latency-check`, { mode: "no-cors", cache: "no-store", signal });
      return RegionID;
    }));
  } catch {
    return undefined;
  }
}

export class Tailnet {
  // on: { login(url), status(text), devices([{ name, ip, online }], ownIp) }
  static async join({ remember }, on) {
    const [homeDerp] = await Promise.all([nearestRelay(), init()]);
    if (!remember) forgetNode();
    const net = new Tailnet();
    net.client = TailnetClient.start({ hostname: HOSTNAME, ephemeral: !remember, homeDerp }, {
      status: on.status,
      authUrl: on.login,
      log: (line) => console.log(`tailscale: ${line}`),
      netmap(json) {
        const { self, peers } = JSON.parse(json);
        if (!self.ip) return;
        on.devices(peers
          // Not other visits to this page. Tailscale numbers devices of the same name.
          .filter(({ name, ip }) => ip && !new RegExp(`^${HOSTNAME}(-\\d+)?$`).test(name)).map(({ name, ip, online }) => ({ name: name || ip, ip, online }))
          .sort((a, b) => b.online - a.online || a.name.localeCompare(b.name)), self.ip);
      },
    });
    return net;
  }

  leave({ forget }) {
    if (forget) this.client.forget();
    else this.client.stop();
  }

  // Throws if no device has the address. For `callbacks` see tcp.rs in patches/tailfeather-web.
  dial(ip, port, callbacks) { return this.client.dial(ip, port, callbacks); }
}

// Carries the TCP connections of the emulator in the worker, and gives what handles its messages.
// `dial` is as above, but gives a promise.
export function carry(worker, dial) {
  const connections = new Map();
  return async (m) => {
    if (m.type === "open") {
      const c = { sent: 0, taken: 0, go: null, tcp: null, open: false };
      const end = (type) => {
        c.go?.();
        worker.postMessage({ type, id: m.id });
      };
      connections.set(m.id, c);
      try {
        const tcp = await dial(m.ip, m.port, {
          open() { c.open = true; worker.postMessage({ type: "opened", id: m.id }); },
          data(bytes) {
            c.sent += bytes.length;
            worker.postMessage({ type: "data", id: m.id, bytes }, [bytes.buffer]);
            if (c.sent - c.taken >= HIGH_WATER) return new Promise((go) => { c.go = go; });
          },
          closed(reason) {
            if (reason) console.log(`tailscale: ${m.ip}:${m.port}: ${reason}`);
            end(c.open ? "end" : "failed");
          },
        });
        // The firmware may have given up meanwhile.
        if (connections.has(m.id)) c.tcp = tcp;
        else tcp.close();
      } catch (e) {
        console.log(`tailscale: ${m.ip}:${m.port}: ${e.message}`);
        end("failed");
      }
      return;
    }
    const c = connections.get(m.id);
    if (!c) return;
    // It sends nothing before the connection is open.
    if (m.type === "data") c.tcp?.send(m.bytes);
    else if (m.type === "taken") {
      c.taken = m.total;
      if (c.sent - c.taken < HIGH_WATER / 2) { c.go?.(); c.go = null; }
    } else if (m.type === "close") {
      connections.delete(m.id);
      c.go?.();
      c.tcp?.close();
    }
  };
}

export { forgetNode };
