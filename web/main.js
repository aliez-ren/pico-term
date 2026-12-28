// What comes before the PicoCalc: joining the tailnet, and choosing the first server.
import { start } from "./device.js";
import { Tailnet, forgetNode } from "./tailnet.js";

const $ = (id) => document.getElementById(id);
const FILES = "pico-term.files"; // In localStorage, if the user wants that: the files on the SD card
const LANGUAGES = [[/^zh-(hant|tw|hk|mo)/i, "zh-hant"], [/^zh/i, "zh-hans"], [/^ja/i, "ja"], [/^/, "en"]];

let files = {}, remember = false, net = null, started = false;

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

function config() {
  try { return JSON.parse(new TextDecoder().decode(files["CONFIG.JSN"])); } catch { /* None yet */ }
  const language = LANGUAGES.find(([tag]) => tag.test(navigator.language))[1];
  // The emulated access point lets any name and password join.
  return { wifi_ssid: "PicoCalc-Sim", wifi_pass: "picocalc", language, servers: [], active_server: 0 };
}

function boot() {
  started = true;
  $("server").hidden = true;
  $("add").hidden = false;
  save();
  start({ ...files }, (worker) => net.serve(worker), (name, bytes) => { files[name] = bytes; save(); });
}

function step(id) { for (const form of ["join", "server"]) $(form).hidden = form !== id; }

let devices = [];
function showDevices() {
  const chosen = $("device-ip").value;
  $("device-ip").replaceChildren(...devices.map(({ name, ip, online }) =>
    new Option(`${name} · ${ip}${online ? "" : " (offline)"}`, ip)));
  if (devices.some(({ ip }) => ip === chosen)) $("device-ip").value = chosen;
  $("no-devices").hidden = devices.length > 0;
  $("connect").disabled = devices.length === 0;
}

async function join(tab) {
  $("join-button").disabled = true;
  $("network").textContent = "Connecting to Tailscale";
  let joined = false;
  net = await Tailnet.join({ remember }, {
    status(text) { $("network").textContent = `Tailscale: ${text}`; },
    login(url) {
      $("login").hidden = !url;
      if (!url) return;
      step("join");
      // It goes into a link and a tab, so nothing but a web page.
      if (new URL(url).protocol !== "https:") throw new Error("not a login page");
      $("login-link").href = url;
      if (tab && !tab.closed) tab.location.replace(url);
      tab = null;
    },
    devices(all) {
      devices = all;
      showDevices();
      if (joined) return;
      joined = true;
      // Known since an earlier visit, or by the browser, so the tab was not needed.
      if (tab && !tab.closed) tab.close();
      if (config().servers.length) { step(null); boot(); } else step("server");
    },
  });
}

$("join").addEventListener("submit", (e) => {
  e.preventDefault();
  remember = $("remember").checked;
  // Browsers let a page open a tab only right after a click, and the address comes later.
  const tab = open("", "_blank");
  if (tab) tab.opener = null;
  join(tab).catch((error) => { $("network").textContent = `Error: ${error.message}`; $("join-button").disabled = false; });
});

$("server").addEventListener("submit", (e) => {
  e.preventDefault();
  const form = new FormData(e.target), c = config();
  const host = form.get("ip"), user = form.get("user").trim(), kind = form.get("kind");
  const alias = devices.find(({ ip }) => ip === host)?.name ?? "";
  c.servers = c.servers.filter((s) => !(s.host === host && s.user === user && s.kind === kind));
  c.active_server = c.servers.push({ alias, host, user, pass: form.get("pass"), kind }) - 1;
  files["CONFIG.JSN"] = new TextEncoder().encode(JSON.stringify(c));
  if (form.get("key").trim()) files["SSH.KEY"] = new TextEncoder().encode(`${form.get("key").trim()}\n`);
  e.target.reset();
  boot();
});

$("add").addEventListener("click", () => { $("server").hidden = !$("server").hidden; });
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
    $("join-button").disabled = true;
    $("network").textContent = "The PicoCalc is already on in another tab.";
    return;
  }
  load();
  $("remember").checked = remember;
  $("forget").hidden = !remember;
  if (remember) join(null).catch((error) => { $("network").textContent = `Error: ${error.message}`; });
  document.body.dataset.ready = "true";
  await new Promise(() => {});
});
