// The PicoCalc is on from the start. Only when it wants to connect to something, a dialog asks to
// sign in to Tailscale, and the time stands still for the PicoCalc until that is done. Everything
// else is chosen on the PicoCalc, whose firmware gets the list of devices from here.
import { pause, pressedAt, start } from "./device.js";
import { Tailnet, carry, forgetNode } from "./tailnet.js";

const $ = (id) => document.getElementById(id);
const FILES = "pico-term.files"; // In localStorage, if the user wants that: the files on the SD card
const LANGUAGES = [[/^zh-(hant|tw|hk|mo)/i, "zh-hant"], [/^zh/i, "zh-hans"], [/^ja/i, "ja"], [/^/, "en"]];

// ---- The SD card

let files = {}, remember = false;

const base64 = (bytes) => btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
const bytesOf = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

function load() {
  try {
    const saved = JSON.parse(localStorage.getItem(FILES));
    if (!saved) return;
    files = Object.fromEntries(Object.entries(saved).map(([name, text]) => [name, bytesOf(text)]));
    remember = true;
  } catch { /* As on the first visit */ }
}
function save() {
  if (!remember) return;
  try {
    localStorage.setItem(FILES, JSON.stringify(Object.fromEntries(Object.entries(files).map(([name, b]) => [name, base64(b)]))));
  } catch (e) { console.log(`cannot save: ${e.message}`); }
}

// What the input methods need. They are large, but service-worker.js keeps them.
const DICTIONARIES = "pico-term.dictionaries"; // In localStorage: their names
const dictionaries = {};

async function getDictionary(name, progress) {
  const answer = await fetch(`dictionaries/${name}.gz`);
  if (!answer.ok) throw new Error(`HTTP ${answer.status}`);
  const total = Number(answer.headers.get("content-length"));
  let done = 0;
  const count = new TransformStream({
    transform(bytes, to) {
      done += bytes.length;
      if (total) progress(Math.min(100, Math.round(done / total * 100)));
      to.enqueue(bytes);
    },
  });
  const file = answer.body.pipeThrough(count).pipeThrough(new DecompressionStream("gzip"));
  dictionaries[name] = new Uint8Array(await new Response(file).arrayBuffer());
}
function saveDictionaries() {
  const names = Object.keys(dictionaries);
  if (remember && names.length) localStorage.setItem(DICTIONARIES, JSON.stringify(names));
}
async function loadDictionaries() {
  let names = [];
  try { names = JSON.parse(localStorage.getItem(DICTIONARIES)) ?? []; } catch { /* None */ }
  // Without one, the PicoCalc says that it is missing.
  await Promise.allSettled(names.map((name) => getDictionary(name, () => {})));
}

const parse = (bytes) => { try { return JSON.parse(new TextDecoder().decode(bytes)); } catch { return null; } };
function config() {
  return parse(files["CONFIG.JSN"]) ?? {
    // The emulated access point lets any name and password join.
    wifi_ssid: "PicoCalc-Sim", wifi_pass: "picocalc", servers: [], active_server: 0,
    language: LANGUAGES.find(([tag]) => tag.test(navigator.language))[1],
  };
}
function setConfig(c) { files["CONFIG.JSN"] = new TextEncoder().encode(JSON.stringify(c)); }

function boot() {
  // With a language and a network, or the PicoCalc would ask for them first.
  // `web` tells the firmware that Tailscale is here.
  setConfig({ ...config(), web: true });
  readers.clear();
  start({ ...files, ...dictionaries }, (worker) => carry(worker, dial), (name, bytes) => {
    if (name === "CONFIG.JSN" && !parse(bytes)) return; // Not written completely
    files[name] = bytes;
    save();
  });
}

// ---- Tailscale

let net = null, network = null;
let joining = false, isJoined = false;
// Resolved when there is a list of devices, or when that takes a login.
let settle, settled;
let login = 0; // Counts, as an earlier one may still have something to say

async function join(tab) {
  const mine = ++login;
  joining = true;
  settled = new Promise((resolve) => { settle = resolve; });
  try {
    net = await Tailnet.join({ remember }, {
      status(text) { $("network").textContent = `Tailscale: ${text}`; },
      login(url) {
        if (mine !== login) return;
        $("login").hidden = !url;
        if (!url) return;
        // It goes into a link and a tab, so nothing but a web page.
        if (new URL(url).protocol !== "https:") throw new Error("not a login page");
        $("login-link").href = url;
        if (tab && !tab.closed) tab.location.replace(url);
        tab = null;
        settle();
      },
      devices(devices, ip) {
        if (mine !== login) return;
        network = JSON.stringify({ address: ip, devices: devices.map(({ name, ip, online }) => ({ name, address: ip, online })) });
        for (const tell of readers) tell();
        if (isJoined) return;
        isJoined = true;
        // Known since an earlier visit, or by the browser, so the tab was not needed.
        if (tab && !tab.closed) tab.close();
        settle();
        answer(true);
      },
    });
  } catch (error) {
    joining = false;
    tab?.close();
    $("network").textContent = `Error: ${error.message}`;
    $("join-button").disabled = false;
    settle();
  }
}

// What the firmware reads in place of its own Tailscale, which cannot work in a browser: see
// firmware/src/tailscale/web.rs.
const DEVICES = "100.100.100.100";
const readers = new Set();
function serveDevices(callbacks) {
  const tell = () => callbacks.data(new TextEncoder().encode(`${network}\n`));
  readers.add(tell);
  callbacks.open();
  tell();
  return {
    send(bytes) { if (new TextDecoder().decode(bytes).includes("login")) loginAgain(); else tell(); },
    close() { readers.delete(tell); },
  };
}

// What the firmware asks for in place of GitHub, from which a page may not read. See
// firmware/src/update.rs. Writing it to the small card in there would take minutes. So this puts it on the
// card, and starts the PicoCalc again.
const DICTIONARIES_PORT = 81;
function serveDictionaries(callbacks) {
  callbacks.open();
  return {
    async send(bytes) {
      const name = /^GET \/([A-Z]+\.DIC)\.gz /.exec(new TextDecoder().decode(bytes))?.[1];
      if (!name) return;
      // It has just written that the input method is on, which the worker sees soon.
      await new Promise((go) => setTimeout(go, 1500));
      pause(true);
      const progress = (percent) => { $("status").textContent = `Getting the dictionary: ${percent}%`; };
      try {
        await getDictionary(name, progress);
        saveDictionaries();
        boot();
      } catch (error) {
        console.log(`${name}: ${error.message}`);
        pause(false);
        callbacks.data(new TextEncoder().encode("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"));
      }
    },
    close() {},
  };
}

function loginAgain() {
  leave();
  isJoined = joining = false;
  // All its connections are gone.
  boot();
  ask();
}
function leave() {
  login++;
  net?.leave({ forget: true });
  net = null;
  forgetNode();
}

let declinedAt = -1;

// For a connection of the firmware. Asks for whatever is missing, and only then connects.
async function dial(ip, port, callbacks) {
  // What Emscripten makes up for names. Only updates use one, and GitHub cannot be reached.
  if (ip.startsWith("172.29.")) throw new Error("no names here");
  if (ip === DEVICES && port === DICTIONARIES_PORT) return serveDictionaries(callbacks);
  // After an earlier visit it needs no login, unless that is over.
  if (joining) await settled;
  if (!isJoined) {
    // Not again and again for what the firmware does by itself.
    if (declinedAt >= pressedAt || !await ask(ip)) throw new Error("declined");
  }
  return ip === DEVICES ? serveDevices(callbacks) : net.dial(ip, port, callbacks);
}

// ---- The dialog

let asking = null, answer = () => {};

// Opens it, or waits for the one that is open. Gives whether the page is signed in then.
function ask(ip) {
  if (asking) return asking;
  $("wanted").textContent = `The PicoCalc wants to connect to ${ip}.`;
  $("wanted").hidden = !ip || ip === DEVICES;
  $("network").textContent = "";
  $("join-button").disabled = false;
  pause(true);
  $("dialog").showModal();
  asking = new Promise((resolve) => {
    // Not from the close event: that does not come while the login page is in front of this one.
    answer = (joined) => {
      asking = null;
      answer = () => {};
      $("dialog").close();
      if (!joined) declinedAt = performance.now();
      pause(false);
      resolve(joined);
    };
  });
  return asking;
}

$("join").addEventListener("submit", (e) => {
  e.preventDefault();
  // It is at it already, and the dialog was closed meanwhile or the earlier login is over.
  if (joining) return void (!$("login").hidden && $("login-link").click());
  remember = $("remember").checked;
  $("forget").hidden = !remember;
  save();
  saveDictionaries();
  $("join-button").disabled = true;
  $("network").textContent = "Connecting to Tailscale";
  // Browsers let a page open a tab only right after a click, and the address comes later. From the Home
  // Screen of iOS there are no tabs, so the link in the dialog opens it.
  const tab = navigator.standalone ? null : open("", "_blank");
  if (tab) tab.opener = null;
  join(tab);
});

$("not-now").addEventListener("click", () => answer(false));
// With Escape.
$("dialog").addEventListener("close", () => { if (!$("dialog").open) answer(false); });

// ---- Below the PicoCalc

$("forget-button").addEventListener("click", () => {
  if (!confirm("Delete the servers, passwords and the Tailscale login that this browser keeps?")) return;
  remember = false;
  leave();
  localStorage.removeItem(FILES);
  localStorage.removeItem(DICTIONARIES);
  location.reload();
});
// Without "Stay signed in", nothing is to be left behind.
addEventListener("pagehide", () => { if (net && !remember) net.leave({ forget: true }); });
// A page from the back/forward cache has no network any more.
addEventListener("pageshow", (e) => { if (e.persisted) location.reload(); });

// Two tabs would be the same device.
navigator.locks.request("pico-term", { ifAvailable: true }, async (lock) => {
  if (!lock) {
    $("status").textContent = "The PicoCalc is already on in another tab.";
    return;
  }
  load();
  $("remember").checked = remember;
  $("forget").hidden = !remember;
  if (remember) {
    join(null);
    await loadDictionaries();
  }
  boot();
  document.body.dataset.ready = "true";
  // Only now, as it gets all files again. Without it, the page needs a network to start.
  navigator.serviceWorker?.register("service-worker.js").catch((e) => console.log(`no service worker: ${e.message}`));
  await new Promise(() => {});
});
