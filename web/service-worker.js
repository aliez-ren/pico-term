// Lets the page start without a network. With one, everything comes from there, so a new version is there
// at once.
"use strict";
const CACHE = "pico-term"; // Other pages of the origin have theirs next to it
// All that it needs to start. Dictionaries are added when they are used.
const FILES = ["./", "style.css", "main.js", "device.js", "tailnet.js", "sim-worker.js", "picocalc-sim-web.js",
  "picocalc-sim-web.wasm", "chassis.wasm", "tailnet/tailfeather_web.js", "tailnet/tailfeather_web_bg.wasm",
  "firmware.uf2.gz", "manifest.webmanifest", "icon.svg", "icon-192.png"];

self.addEventListener("install", (e) => {
  self.skipWaiting();
  e.waitUntil(caches.open(CACHE).then((cache) => cache.addAll(FILES)));
});
self.addEventListener("activate", (e) => e.waitUntil(self.clients.claim()));

self.addEventListener("fetch", (e) => {
  const { request } = e;
  // Not what goes to Tailscale.
  if (request.method !== "GET" || !request.url.startsWith(self.registration.scope)) return;
  const answer = fetch(request);
  e.respondWith(answer.catch(async (error) => {
    const kept = await (await caches.open(CACHE)).match(request);
    if (kept) return kept;
    throw error;
  }));
  // Before the page reads it.
  const copy = answer.then((response) => (response.status === 200 ? response.clone() : null));
  e.waitUntil(copy.then(async (response) => response && (await caches.open(CACHE)).put(request, response)).catch(() => {}));
});
