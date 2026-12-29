// The PicoCalc on the page: its shell and keyboard (crates/picocalc-chassis) around the LCD, and the
// emulator in a worker.
const SCALE = 2; // Pixels of the shell's picture for each of the LCD
const K = { alt: 0xa1, lshift: 0xa2, rshift: 0xa3, ctrl: 0xa5, bs: 8, tab: 9, enter: 10, space: 32, esc: 0xb1,
  left: 0xb4, up: 0xb5, down: 0xb6, right: 0xb7, del: 0xd4, caps: 0xc1, f1: 0x81 };

// By the key's position, so that it works whatever the layout or input method. [key, needs Shift]
const CODES = {
  Enter: [K.enter], NumpadEnter: [K.enter], Backspace: [K.bs], Tab: [K.tab], Escape: [K.esc], Delete: [K.del],
  Space: [K.space], ArrowUp: [K.up], ArrowDown: [K.down], ArrowLeft: [K.left], ArrowRight: [K.right],
  ShiftLeft: [K.lshift], ShiftRight: [K.rshift], ControlLeft: [K.ctrl], ControlRight: [K.ctrl],
  AltLeft: [K.alt], AltRight: [K.alt], PageUp: [K.up, 1], PageDown: [K.down, 1], Home: [K.tab, 1], End: [K.del, 1],
};
for (let i = 0; i < 26; i++) CODES[`Key${String.fromCharCode(65 + i)}`] = [97 + i];
for (let i = 0; i < 10; i++) CODES[`Digit${i}`] = [48 + i];
for (let i = 0; i < 10; i++) CODES[`F${i + 1}`] = [K.f1 + (i % 5), i >= 5 ? 1 : 0];
for (const [code, ch] of Object.entries({ Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]", Backslash: "\\",
  Semicolon: ";", Quote: "'", Comma: ",", Period: ".", Slash: "/", Backquote: "`" })) CODES[code] = [ch.charCodeAt(0)];

const $ = (id) => document.getElementById(id);

const { instance } = await WebAssembly.instantiate(await (await fetch("chassis.wasm")).arrayBuffer(), {});
const x = instance.exports;
const chassis = x.picocalc_chassis_new(SCALE);
// The library has no malloc to call; a chassis of its own is memory that nothing else uses.
const scratch = x.picocalc_chassis_new(1);
const mem = () => new DataView(x.memory.buffer);
const pair = (f) => { f(scratch, scratch + 4); return [mem().getUint32(scratch, true), mem().getUint32(scratch + 4, true)]; };
const [W, H] = pair((a, b) => x.picocalc_chassis_size(SCALE, a, b));
const [lcdX, lcdY] = pair((a, b) => x.picocalc_chassis_lcd_origin(chassis, a, b));

const shell = $("shell"), lcd = $("lcd");
shell.width = W;
shell.height = H;
$("device").style.aspectRatio = `${W} / ${H}`;
$("device").style.setProperty("--ratio", W / H);
for (const [name, part] of Object.entries({ x: lcdX / W, y: lcdY / H, w: (320 * SCALE) / W, h: (320 * SCALE) / H })) {
  lcd.style.setProperty(`--${name}`, `${part * 100}%`);
}
const shellCtx = shell.getContext("2d"), lcdCtx = lcd.getContext("2d", { alpha: false });

function drawShell() {
  const p = x.picocalc_chassis_draw(chassis);
  if (!p) return;
  const src = new Uint32Array(x.memory.buffer, p, W * H), img = new ImageData(W, H), out = new Uint32Array(img.data.buffer);
  for (let i = 0; i < src.length; i++) {
    const v = src[i];
    out[i] = (v & 0xff00ff00) | ((v >>> 16) & 0xff) | ((v & 0xff) << 16);
  }
  shellCtx.putImageData(img, 0, 0);
}
drawShell();

let worker = null, paused = false;
const show = (text) => { $("status").textContent = text; };

// Starts the PicoCalc, or starts it again, with these files on its SD card. `serve` gets the worker
// and gives what handles the messages about connections; `keep` gets each file that changed.
export function start(files, serve, keep) {
  if (worker) {
    worker.onmessage = null;
    worker.terminate();
  }
  paused = false;
  worker = new Worker("sim-worker.js");
  const network = serve(worker);
  worker.onerror = (e) => show(`Error: ${e.message}`);
  worker.onmessage = ({ data }) => {
    if (data.type === "frame") lcdCtx.putImageData(new ImageData(new Uint8ClampedArray(data.pixels), 320, 320), 0, 0);
    else if (data.type === "ready") {
      show("Starting up");
      if (paused) pause(true);
    }
    else if (data.type === "error") show(`Error: ${data.message}`);
    else if (data.type === "file") keep(data.name, data.bytes);
    else if (data.type === "speed") {
      show(`${Math.round(data.speed * 100)}% of real speed`);
      x.picocalc_chassis_show_caps_lock(chassis, data.caps);
      drawShell();
    } else network(data);
  };
  worker.postMessage({ files });
}

// Stops the time for the PicoCalc, and its keyboard.
export function pause(on) {
  if (on) releaseAll();
  paused = on;
  worker?.postMessage({ type: "pause", on });
}

// When a key was pressed last.
export let pressedAt = 0;

// A tap can be shorter than the keyboard controller's 16 ms or so between scans.
const MIN_DOWN_MS = 40;
const downAt = new Map();
function send(key, down) {
  if (down) downAt.set(key, pressedAt = performance.now());
  const wait = down ? 0 : Math.max(0, MIN_DOWN_MS - (performance.now() - (downAt.get(key) ?? 0)));
  setTimeout(() => worker?.postMessage({ type: "key", key, down }), wait);
  x.picocalc_chassis_show_key(chassis, key, down);
  drawShell();
}

function emit(call) {
  const n = call(scratch), v = mem(), events = [];
  for (let i = 0; i < n; i++) events.push([v.getUint8(scratch + i * 2), !!v.getUint8(scratch + i * 2 + 1)]);
  for (const [key, down] of events) send(key, down);
  drawShell();
}

const at = (e) => { const r = shell.getBoundingClientRect(); return [((e.clientX - r.left) / r.width) * W, ((e.clientY - r.top) / r.height) * H]; };
const mouse = (e, down) => { const [px, py] = at(e); emit((out) => x.picocalc_chassis_mouse(chassis, px, py, down, out)); };
shell.addEventListener("pointerdown", (e) => { e.preventDefault(); shell.setPointerCapture(e.pointerId); mouse(e, true); });
shell.addEventListener("pointermove", (e) => mouse(e, e.buttons !== 0));
for (const t of ["pointerup", "pointercancel"]) shell.addEventListener(t, (e) => mouse(e, false));

// A double click on the LCD lets it fill the page, and another one, anywhere, brings the rest back. Not
// from dblclick, which not every browser sends for taps.
const DOUBLE_MS = 400, DOUBLE_PX = 30;
let tapped = null;
addEventListener("pointerup", (e) => {
  const page = document.documentElement;
  if (!e.isPrimary || e.button !== 0 || e.target.closest?.("dialog")) return;
  if (e.target !== lcd && !page.classList.contains("zoomed")) { tapped = null; return; }
  const last = tapped;
  tapped = { at: e.timeStamp, x: e.clientX, y: e.clientY };
  if (!last || tapped.at - last.at > DOUBLE_MS || Math.hypot(tapped.x - last.x, tapped.y - last.y) > DOUBLE_PX) return;
  tapped = null;
  page.classList.toggle("zoomed");
});

// iOS zooms the page on a double tap and with two fingers, whatever style.css and the viewport say, and then
// there is no way back. Pointer events come all the same, but no clicks, which only links and buttons need.
addEventListener("touchstart", (e) => { if (!e.target.closest?.("a, button, dialog")) e.preventDefault(); }, { passive: false });
addEventListener("gesturestart", (e) => e.preventDefault(), { passive: false });

const held = new Map();
addEventListener("keydown", (e) => {
  const map = CODES[e.code] || (e.code === "CapsLock" ? [K.caps] : null);
  if (!map || e.metaKey || !worker || paused) return;
  e.preventDefault();
  if (e.repeat || held.has(e.code)) return;
  const [key, shift] = map;
  const synth = shift && !e.shiftKey;
  held.set(e.code, { key, synth });
  if (synth) send(K.lshift, true);
  send(key, true);
  // macOS reports Caps Lock going on as a press alone, and going off as a release alone.
  if (key === K.caps) release(e.code);
});
function release(code) {
  const h = held.get(code);
  if (!h) return;
  held.delete(code);
  send(h.key, false);
  if (h.synth) send(K.lshift, false);
  if (h.key < K.alt || h.key > K.ctrl) emit((out) => x.picocalc_chassis_release_latched(chassis, out));
}
addEventListener("keyup", (e) => {
  if (e.code === "CapsLock" && /Mac/.test(navigator.platform)) { send(K.caps, true); send(K.caps, false); return; }
  release(e.code);
  // macOS sends no keyup for keys let go while Cmd is down.
  if (e.key === "Meta") for (const code of [...held.keys()]) release(code);
});
function releaseAll() {
  for (const code of [...held.keys()]) release(code);
  emit((out) => x.picocalc_chassis_release_all(chassis, out));
}
addEventListener("blur", releaseAll);
