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
  start({ ...files }, (worker) => carry(worker, dial), (name, bytes) => {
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
        $("connect").hidden = true;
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

function loginAgain() {
  leave();
  isJoined = joining = false;
  $("connect").hidden = false;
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
  $("join-button").disabled = true;
  $("network").textContent = "Connecting to Tailscale";
  // Browsers let a page open a tab only right after a click, and the address comes later.
  const tab = open("", "_blank");
  if (tab) tab.opener = null;
  join(tab);
});

$("not-now").addEventListener("click", () => answer(false));
// With Escape.
$("dialog").addEventListener("close", () => { if (!$("dialog").open) answer(false); });

// ---- Below the PicoCalc

$("connect").addEventListener("click", async () => {
  if (!await ask() || readers.size) return;
  // Its Tailscale is off, or waits after an earlier no.
  setConfig({ ...config(), tailscale: true });
  save();
  boot();
});

// Nobody wants to type a key on the PicoCalc.
$("key").addEventListener("click", () => {
  $("has-key").hidden = !files["SSH.KEY"];
  pause(true);
  $("key-dialog").showModal();
});
$("key-dialog").addEventListener("close", () => pause(false));
$("key-cancel").addEventListener("click", () => $("key-dialog").close());
$("key-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const key = $("key-text").value.trim();
  if (key) files["SSH.KEY"] = new TextEncoder().encode(`${key}\n`);
  else delete files["SSH.KEY"];
  $("key-form").reset();
  $("key-dialog").close();
  save();
  boot();
});

$("forget").addEventListener("click", () => {
  if (!confirm("Delete the servers, passwords and the Tailscale login that this browser keeps?")) return;
  remember = false;
  leave();
  localStorage.removeItem(FILES);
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
  if (remember) join(null);
  boot();
  $("connect").hidden = isJoined;
  $("key").hidden = false;
  document.body.dataset.ready = "true";
  await new Promise(() => {});
});
