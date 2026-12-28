// The PicoCalc is on from the start. Only when it wants to connect to something, a dialog asks to
// sign in to Tailscale, and the time stands still for the PicoCalc until that is done.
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
  if (!parse(files["CONFIG.JSN"])) setConfig(config());
  start({ ...files }, (worker) => carry(worker, dial), (name, bytes) => {
    if (name === "CONFIG.JSN") {
      const c = parse(bytes);
      if (!c) return; // Not written completely
      files[name] = bytes;
      if (c.tailscale) return void useOurs(c);
    }
    files[name] = bytes;
    save();
  });
}

// The PicoCalc's own Tailscale was turned on in its settings. It cannot work in a browser, which has
// neither TCP nor UDP, so that of the page takes its place.
async function useOurs(c) {
  setConfig({ ...c, tailscale: false });
  save();
  // If a computer was chosen, it has started again already.
  if (await ask({}) !== "restarted") boot();
}

// ---- Tailscale

let net = null, devices = [];
let joining = false, isJoined = false;
// Resolved when there is a list of devices, or when that takes a login.
let settle, settled = new Promise((resolve) => { settle = resolve; });

async function join(tab) {
  joining = true;
  try {
    net = await Tailnet.join({ remember }, {
      status(text) { $("network").textContent = `Tailscale: ${text}`; },
      login(url) {
        $("login").hidden = !url;
        if (!url) return;
        // It goes into a link and a tab, so nothing but a web page.
        if (new URL(url).protocol !== "https:") throw new Error("not a login page");
        $("login-link").href = url;
        if (tab && !tab.closed) tab.location.replace(url);
        tab = null;
        settle();
      },
      devices(all) {
        devices = all;
        showDevices();
        if (isJoined) return;
        isJoined = true;
        $("add").textContent = "Add a server";
        // Known since an earlier visit, or by the browser, so the tab was not needed.
        if (tab && !tab.closed) tab.close();
        settle();
        if ($("dialog").open) dialogJoined();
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

function showDevices() {
  const chosen = $("device-ip").value;
  $("device-ip").replaceChildren(...devices.map(({ name, ip, online }) =>
    new Option(`${name} · ${ip}${online ? "" : " (offline)"}`, ip)));
  if (devices.some(({ ip }) => ip === chosen)) $("device-ip").value = chosen;
  $("no-devices").hidden = devices.length > 0;
  $("connect").disabled = devices.length === 0;
}

let declinedAt = -1;

// For a connection of the firmware. Asks for whatever is missing, and only then connects.
async function dial(ip, port, callbacks) {
  // What Emscripten makes up for names. Only updates use one, and GitHub cannot be reached.
  if (ip.startsWith("172.29.")) throw new Error("no names here");
  for (;;) {
    // After an earlier visit it needs no login, unless that is over.
    if (joining) await settled;
    if (isJoined) {
      try { return net.dial(ip, port, callbacks); } catch (e) { console.log(`tailscale: ${e.message}`); }
    }
    // Not again and again for what the firmware does by itself.
    if (declinedAt >= pressedAt) throw new Error("declined");
    if (await ask({ ip }) !== "joined") throw new Error("declined");
  }
}

// ---- The dialog

let asking = null, answer = () => {};

// Opens it, or waits for the one that is open. Gives "joined", "restarted" with another server, or "".
function ask({ ip }) {
  if (asking) return asking;
  $("wanted").textContent = !ip ? "" : isJoined
    ? `${ip} is not in your Tailscale network. A web page can reach nothing else.`
    : `The PicoCalc wants to connect to ${ip}.`;
  $("wanted").hidden = !ip;
  $("network").textContent = "";
  $("join-button").disabled = false;
  showStep();
  pause(true);
  $("dialog").showModal();
  asking = new Promise((resolve) => {
    // Not from the close event: that does not come while the login page is in front of this one.
    answer = (result) => {
      asking = null;
      answer = () => {};
      $("dialog").close();
      if (!result) declinedAt = performance.now();
      if (result !== "restarted") pause(false);
      resolve(result);
    };
    // For a connection, being signed in is enough. Otherwise a computer is to be chosen.
    dialogJoined = () => { if (ip) answer("joined"); else showStep(); };
  });
  return asking;
}
let dialogJoined = () => {};

function showStep() {
  $("title").textContent = isJoined ? "Add a server" : "Connect Tailscale";
  $("join").hidden = isJoined;
  $("server").hidden = !isJoined;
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

$("server").addEventListener("submit", (e) => {
  e.preventDefault();
  const form = new FormData(e.target), c = config();
  const host = form.get("ip"), user = form.get("user").trim(), kind = form.get("kind");
  const alias = devices.find(({ ip }) => ip === host)?.name ?? "";
  c.servers = c.servers.filter((s) => !(s.host === host && s.user === user && s.kind === kind));
  c.active_server = c.servers.push({ alias, host, user, pass: form.get("pass"), kind }) - 1;
  setConfig(c);
  if (form.get("key").trim()) files["SSH.KEY"] = new TextEncoder().encode(`${form.get("key").trim()}\n`);
  e.target.reset();
  save();
  answer("restarted");
  boot();
});

for (const button of document.querySelectorAll(".cancel")) button.addEventListener("click", () => answer(""));
// With Escape.
$("dialog").addEventListener("close", () => { if (!$("dialog").open) answer(""); });

// ---- Below the PicoCalc

$("add").addEventListener("click", () => ask({}));
$("forget").addEventListener("click", () => {
  if (!confirm("Delete the servers, passwords and the Tailscale login that this browser keeps?")) return;
  remember = false;
  net?.leave({ forget: true });
  forgetNode();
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
  $("add").hidden = false;
  document.body.dataset.ready = "true";
  await new Promise(() => {});
});
