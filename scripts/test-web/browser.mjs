// The part of run.sh in the browser: signs in, connects, types, and comes back. Chromium is driven
// over its DevTools protocol, so this needs no packages.
import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";

const { PAGE, OFFLINE_PORT, TMP, CONFIG, OUT } = process.env;
const kind = process.argv[2]; // The scenario, and except for "typed" what the server runs
const started = performance.now();
const seconds = (since = started) => `${((performance.now() - since) / 1000).toFixed(1)} s`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failed = false;
const ok = (what) => console.log(`ok   ${kind}: ${what}`);
const bad = (what) => { failed = true; console.log(`BAD  ${kind}: ${what}`); };

const chromium = spawn("chromium", ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${TMP}/chromium-${kind}`,
  "--ignore-certificate-errors", "--no-first-run", "--disable-gpu", "--window-size=1000,1100", "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
const browserUrl = await new Promise((resolve, reject) => {
  let text = "";
  chromium.stderr.on("data", (b) => { text += b; const m = /ws:\/\/\S+/.exec(text); if (m) resolve(m[0]); });
  chromium.once("exit", () => reject(new Error(`Chromium ended: ${text}`)));
});
const http = browserUrl.replace("ws:", "http:").replace(/\/devtools.*/, "");

const log = [];
class Page {
  static async open(url) {
    const { id, webSocketDebuggerUrl } = await (await fetch(`${http}/json/new?about:blank`, { method: "PUT" })).json();
    const page = Page.last = new Page();
    Object.assign(page, { id, next: 1, waiting: new Map(), ws: new WebSocket(webSocketDebuggerUrl) });
    await new Promise((r) => { page.ws.onopen = r; });
    page.ws.onmessage = ({ data }) => {
      const m = JSON.parse(data);
      if (m.id) { page.waiting.get(m.id)?.(m); page.waiting.delete(m.id); }
      if (m.method === "Runtime.consoleAPICalled") log.push(m.params.args.map((a) => a.value).join(" "));
      if (m.method === "Runtime.exceptionThrown") log.push(`EXCEPTION ${m.params.exceptionDetails.exception?.description}`);
      if (m.method === "Fetch.requestPaused") page.held = m.params.requestId;
      if (m.method === "Log.entryAdded") log.push(`${m.params.entry.level}: ${m.params.entry.text}`);
    };
    for (const domain of ["Runtime", "Log", "Page"]) await page.call(`${domain}.enable`);
    await page.call("Page.navigate", { url });
    return page;
  }
  async call(method, params = {}) {
    const id = this.next++;
    this.ws.send(JSON.stringify({ id, method, params }));
    const { result, error } = await new Promise((resolve, reject) => {
      this.waiting.set(id, resolve);
      setTimeout(() => reject(new Error(`${method}: no answer`)), 8000).unref();
    });
    if (error) throw new Error(`${method}: ${error.message}`);
    return result;
  }
  async eval(expression) {
    const { result, exceptionDetails } = await this.call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true, userGesture: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  }
  async until(what, expression, limit = 30) {
    const since = performance.now();
    for (;;) {
      const value = await this.eval(expression).catch(() => null);
      if (value) { ok(`${what}: ${seconds(since)}`); return value; }
      if (performance.now() - since > limit * 1000) { throw new Error(`${what}: not after ${limit} s`); }
      await sleep(50);
    }
  }
  // Until nothing on the LCD has changed for two seconds. Gives what it shows, and since when.
  async settled(limit) {
    const lcd = `document.getElementById("lcd").toDataURL()`, since = performance.now();
    let shows = await this.eval(lcd), at = since;
    while (performance.now() - at < 2000) {
      if (performance.now() - since > limit * 1000) throw new Error(`the screen still changes after ${limit} s`);
      await sleep(200);
      const now = await this.eval(lcd);
      if (now !== shows) { shows = now; at = performance.now(); }
    }
    return { shows, after: `${((at - since) / 1000).toFixed(1)} s` };
  }
  async shot(name) {
    const { data } = await this.call("Page.captureScreenshot");
    writeFileSync(`${OUT}/${name}.png`, Buffer.from(data, "base64"));
  }
  async key(code) {
    for (const type of ["rawKeyDown", "keyUp"]) { await this.call("Input.dispatchKeyEvent", { type, code, key: code }); await sleep(60); }
  }
  async type(text) {
    const codes = { " ": "Space", "\n": "Enter", "-": "Minus", "/": "Slash", ".": "Period", ";": "Semicolon" };
    for (const c of text) await this.key(codes[c] ?? (/\d/.test(c) ? `Digit${c}` : `Key${c.toUpperCase()}`));
  }
  close() { return fetch(`${http}/json/close/${this.id}`); }
}
const visible = (id) => `document.getElementById(${JSON.stringify(id)}).checkVisibility()`;
const logins = () => readFileSync(`${TMP}/logins`, "utf8").split("\n").filter((line) => line === kind).length;
async function wait(what, limit, done) {
  const since = performance.now();
  while (!done()) {
    if (performance.now() - since > limit * 1000) throw new Error(`${what}: not after ${limit} s`);
    await sleep(20);
  }
  ok(`${what}: ${seconds(since)}`);
}
// The PicoCalc asks whether the key of a new server is the right one, once it has reached it.
async function trust(page, what, limit, done) {
  const since = performance.now();
  while (!done()) {
    if (performance.now() - since > limit * 1000) throw new Error(`${what}: not after ${limit} s`);
    await page.settled(20);
    await page.shot(`${kind}-key`);
    // Does nothing anywhere else.
    await page.key("KeyY");
    await sleep(500);
  }
  ok(`${what}, after the question about its key: ${seconds(since)}`);
}
// The shell makes a file, so what is typed gets there.
async function typed(page) {
  const file = `${TMP}/typed-${kind}`;
  rmSync(file, { force: true });
  await page.type(`touch ${file}\n`);
  await wait("shell", 10, () => existsSync(file));
}
// The PicoCalc is on, and nothing is asked before it wants to connect.
async function open(url = PAGE) {
  const page = await Page.open(url);
  await page.until("page", "document.body?.dataset.ready");
  await page.until("PicoCalc on", `/%/.test(document.getElementById("status").textContent)`);
  await wait("joined the Wi-Fi by itself", 20, () => log.some((line) => line.includes("wifi: joined")));
  await page.settled(20);
  await page.shot(`${kind}-start`);
  if (await page.eval(visible("dialog"))) bad("asks before it has to");
  return page;
}
const press = (id) => `document.getElementById("${id}").click()`;
async function signIn(page, remember) {
  await page.eval(`document.getElementById("remember").checked = ${remember}; ${press("join-button")}`);
  const link = await page.until("login link", `${visible("login")} && document.getElementById("login-link").href`, 15);
  await page.shot(`${kind}-login`);
  execFileSync("headscale", ["-c", CONFIG, "auth", "register", "--auth-id", link.split("/").pop(), "--user", "test"], { stdio: "ignore" });
}
async function keys(page, ...codes) {
  for (const code of codes) await page.key(code);
  await page.settled(20);
}
// On the page of Tailscale, which lists the only other device.
async function choose(page) {
  await page.settled(20);
  await page.shot(`${kind}-devices`);
  const before = logins();
  await keys(page, "Home", "ArrowDown", "ArrowDown", "ArrowDown", "Enter");
  await page.shot(`${kind}-form`);
  await page.type(`${userInfo().username}\n\n\n`);
  if (kind === "herdr-core") await page.key("ArrowRight");
  await page.key("Enter");
  await page.settled(20);
  await page.shot(`${kind}-filled`);
  await page.key("Enter");
  await trust(page, "SSH login", 60, () => logins() > before);
  await page.settled(20);
  await page.shot(`${kind}-panes`);
  await page.key("Enter");
  await page.settled(20);
  await typed(page);
  await page.shot(`${kind}-shell`);
}
// Without the lower bound for the time, which says nothing about anyone.
const kept = `Object.keys(localStorage).filter((k) => k !== "tailfeather.wg-timestamp-floor").sort().join()`;

// A phone with a notch, upright and on its side, and a window: nothing is under the notch, and the LCD
// fills the page after a double click or tap.
async function layout(page) {
  // The login page is still in front, and nobody can touch what is behind it.
  await page.call("Page.bringToFront");
  const box = (id) => `(({ left, top, right, bottom }) => ({ left, top, right, bottom }))(document.getElementById("${id}").getBoundingClientRect())`;
  const twice = async (id, touch) => {
    const { left, top, right, bottom } = await page.eval(box(id));
    const x = (left + right) / 2, y = (top + bottom) / 2;
    for (const clickCount of [1, 2]) {
      if (touch) {
        await page.call("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y }] });
        await page.call("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      } else {
        for (const type of ["mousePressed", "mouseReleased"]) await page.call("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount });
      }
    }
    await sleep(200);
  };
  for (const [name, width, height, touch, insets] of [
    ["upright", 390, 844, true, { top: 59, bottom: 34, left: 0, right: 0 }],
    ["sideways", 844, 390, true, { top: 0, bottom: 21, left: 59, right: 59 }],
    ["window", 1000, 1000, false, { top: 0, bottom: 0, left: 0, right: 0 }],
  ]) {
    await page.call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: touch ? 2 : 1, mobile: touch });
    await page.call("Emulation.setTouchEmulationEnabled", { enabled: touch });
    await page.call("Emulation.setSafeAreaInsetsOverride", { insets });
    await sleep(300);
    const inside = ({ left, top, right, bottom }) => left >= insets.left - 0.5 && top >= insets.top - 0.5 &&
      right <= width - insets.right + 0.5 && bottom <= height - insets.bottom + 0.5;
    const boxes = [await page.eval(box("device")), await page.eval(box("below"))];
    await page.shot(`typed-${name}`);
    if (!boxes.every(inside)) bad(`${name}: under the notch: ${JSON.stringify(boxes)}`);
    if (await page.eval("document.documentElement.scrollHeight > innerHeight || document.documentElement.scrollWidth > innerWidth")) bad(`${name}: it scrolls`);
    await twice("lcd", touch);
    const lcd = await page.eval(box("lcd")), side = Math.min(width - insets.left - insets.right, height - insets.top - insets.bottom);
    await page.shot(`typed-${name}-zoomed`);
    const fills = Math.abs(lcd.right - lcd.left - side) < 1 && Math.abs(lcd.bottom - lcd.top - side) < 1;
    if (fills && inside(lcd) && !await page.eval("!!document.fullscreenElement")) ok(`${name}: the LCD fills the page`);
    else bad(`${name}: zoomed to ${JSON.stringify(lcd)}, not ${side}`);
    await twice("lcd", touch);
    if (JSON.stringify(await page.eval(box("device"))) !== JSON.stringify(boxes[0]) || !await page.eval(visible("shell"))) bad(`${name}: it does not come back`);
  }
}

const scenarios = {
  // Before the picture of the PicoCalc is there, everything is where it is afterwards.
  async loading() {
    const page = await Page.open("about:blank");
    await page.call("Fetch.enable", { patterns: [{ urlPattern: "*/chassis.wasm" }] });
    await page.call("Page.navigate", { url: PAGE });
    await wait("the shell is requested", 20, () => page.held);
    const boxes = async (when) => {
      const all = {};
      for (const [name, width, height] of [["upright", 390, 844], ["sideways", 844, 390], ["window", 1000, 1000]]) {
        await page.call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
        await sleep(200);
        // The text below is centred, and changes.
        all[name] = await page.eval(`["device", "shell", "lcd", "below"].map((id) => {
          const { left, top, width, height } = document.getElementById(id).getBoundingClientRect();
          return id === "below" ? [top, height] : [left, top, width, height];
        })`);
        await page.shot(`loading-${name}-${when}`);
      }
      return all;
    };
    const before = await boxes("before");
    if (await page.eval("document.body.dataset.ready")) bad("it did not wait for the shell");
    await page.call("Fetch.continueRequest", { requestId: page.held });
    await page.until("page", "document.body?.dataset.ready");
    const after = await boxes("after");
    for (const name in before) {
      const moved = before[name].flat().some((v, i) => Math.abs(v - after[name].flat()[i]) > 0.5);
      if (moved) bad(`${name}: moves from ${JSON.stringify(before[name])} to ${JSON.stringify(after[name])}`);
      else ok(`${name}: nothing moves when the shell is there`);
    }
    await page.call("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await page.call("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    // What iOS would zoom on a double tap, and Chromium does not.
    const taken = await page.eval(`["html", "#lcd", "#shell", "#below a", "#join-button"].filter((what) =>
      !document.querySelector(what).dispatchEvent(new TouchEvent("touchstart", { bubbles: true, cancelable: true }))).join()`);
    if (taken === "html,#lcd,#shell") ok("the browser gets no taps but for links and buttons"); else bad(`the browser does not get taps on ${taken}`);
    // Not Input.synthesizePinchGesture, which touches nothing.
    for (const [where, y] of [["on the PicoCalc", 300], ["below it", 740]]) {
      const fingers = (apart) => [195 - apart, 195 + apart].map((x, id) => ({ x, y, id }));
      await page.call("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: fingers(30) });
      for (let apart = 35; apart <= 120; apart += 5) await page.call("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: fingers(apart) });
      await page.call("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      await sleep(200);
      const scale = await page.eval("visualViewport.scale");
      if (scale === 1) ok(`two fingers ${where} do not zoom the page`); else bad(`two fingers ${where} zoom the page to ${scale}`);
    }
  },
  // A server is typed on the PicoCalc, which connects as soon as the page is signed in.
  async typed() {
    const page = await open();
    await keys(page, "Escape");
    await keys(page, "KeyS");
    await keys(page, "End", "ArrowUp", "ArrowUp", "ArrowUp", "Enter");
    await page.shot("typed-servers");
    await keys(page, "Enter");
    await page.type("100.64.0.1\nnosuchuser\n\n\n\n\n");
    const wanted = await page.until("asks for Tailscale", `${visible("wanted")} && document.getElementById("wanted").textContent`);
    if (wanted.includes("100.64.0.1")) ok(wanted); else bad(wanted);
    await page.shot("typed-asks");
    // Longer than the 10 s after which the firmware gives up, if time went by for it.
    await sleep(12000);
    await signIn(page, false);
    await trust(page, "the same connection goes on", 30, () => readFileSync(`${OUT}/sshd.log`, "utf8").includes("nosuchuser"));
    if (await page.eval(visible("dialog"))) bad("the dialog is still there");
    await page.settled(20);
    await page.shot("typed-refused");
    await layout(page);
  },
  // The page has the dictionaries, without Tailscale, and starts the PicoCalc again with one on its card.
  async dictionary() {
    const page = await open();
    const starts = () => log.filter((line) => line.includes("wifi: joined")).length;
    await keys(page, "Escape");
    await keys(page, "KeyS");
    await keys(page, ...Array(6).fill("ArrowDown"), "Enter");
    await page.shot("dictionary-missing");
    await page.key("Enter");
    await wait("starts again", 40, () => starts() > 1);
    await keys(page, "Escape");
    await keys(page, "KeyS");
    await keys(page, ...Array(6).fill("ArrowDown"), "Enter");
    await page.shot("dictionary-there");
    if (await page.eval(visible("dialog"))) bad("asks for Tailscale");
  },
  // The browser may install the page, which then starts without its server, and with a dictionary that it
  // got before.
  async offline() {
    const server = spawn("python3", ["-I", "-m", "http.server", "-b", "127.0.0.1", "-d", `${OUT}/site`, OFFLINE_PORT], { stdio: "ignore" });
    try {
      const url = `http://127.0.0.1:${OFFLINE_PORT}/`;
      for (let i = 0; i < 100 && !await fetch(url).catch(() => null); i++) await sleep(100);
      const page = await open(url);
      const { errors, data } = await page.call("Page.getAppManifest");
      const { installabilityErrors } = await page.call("Page.getInstallabilityErrors");
      if (data && !errors.length && !installabilityErrors.length) ok("can be installed");
      else bad(`cannot be installed: ${JSON.stringify([errors, installabilityErrors])}`);
      await page.until("service worker", "navigator.serviceWorker.ready.then(() => !!navigator.serviceWorker.controller)");
      const dictionary = `fetch("dictionaries/PINYIN.DIC.gz").then((r) => r.arrayBuffer()).then((b) => b.byteLength)`;
      const size = await page.eval(dictionary);
      await page.until("dictionary kept", `caches.open("pico-term").then((c) => c.match("dictionaries/PINYIN.DIC.gz")).then((r) => !!r)`);
      server.kill();
      await new Promise((r) => server.once("exit", r));
      if (await fetch(url).catch(() => null)) bad("the server is still there");
      // Not from the cache that every page has.
      await page.call("Network.setCacheDisabled", { cacheDisabled: true });
      log.length = 0;
      await page.eval("delete document.body.dataset.ready");
      await page.call("Page.reload");
      await page.until("page without its server", "document.body?.dataset.ready");
      await page.until("PicoCalc on without its server", `/%/.test(document.getElementById("status").textContent)`);
      await page.settled(20);
      await page.shot("offline-start");
      if (await page.eval(dictionary) === size) ok("the dictionary is there"); else bad("another dictionary");
    } finally {
      server.kill();
    }
  },
  // Tailscale is turned on on the PicoCalc, which then lists the devices.
  async rex() {
    const page = await open();
    await page.key("Enter");
    await page.until("asks for Tailscale", visible("dialog"), 10);
    if (await page.eval(visible("wanted"))) bad("names the address of the page");
    await page.shot("rex-asks");
    await signIn(page, true);
    await page.until("signed in", `!${visible("dialog")}`);
    await sleep(1000);
    await choose(page);

    await page.type("clear\n");
    const { shows: empty } = await page.settled(20);
    await page.type("seq 100000\n");
    const { after } = await page.settled(60);
    await page.type("clear\n");
    if ((await page.settled(20)).shows === empty) ok(`100,000 lines shown: ${after}`); else bad("another screen after 100,000 lines");

    // Another tab must not be the same device.
    const second = await Page.open(PAGE);
    await second.until("second tab refuses", `document.getElementById("status").textContent.includes("another tab")`);
    await second.close();

    const before = logins();
    await page.call("Page.reload");
    await wait("SSH login after a reload, without signing in", 40, () => logins() > before);
    if (await page.eval(visible("dialog"))) bad("asks after a reload");
    const saved = await page.eval(kept);
    if (saved === "pico-term.files,tailfeather.state") ok(`kept: ${saved}`); else bad(`kept: ${saved}`);
    await page.eval(`window.confirm = () => true; ${press("forget-button")}`);
    await sleep(1500);
    const left = await page.eval(kept);
    if (left) bad(`left after signing out: ${left}`); else ok("nothing left after signing out");
  },
  // The same, but declined at first.
  async "herdr-core"() {
    const page = await open();
    await page.key("Enter");
    await page.until("asks for Tailscale", visible("dialog"), 10);
    await page.eval(press("not-now"));
    await sleep(4000);
    if (await page.eval(visible("dialog"))) bad("asks again after Not now"); else ok("does not ask again after Not now");
    await page.shot("herdr-core-declined");
    // Try again, which is what the PicoCalc has for it.
    await keys(page, "ArrowDown");
    await page.key("Enter");
    await page.until("asks when it is to try again", visible("dialog"), 10);
    await signIn(page, false);
    await page.until("signed in", `!${visible("dialog")}`);
    await sleep(1000);
    await choose(page);

    const before = logins();
    await keys(page, "F1");
    await keys(page, "KeyS");
    await keys(page, "End", "ArrowUp", "ArrowUp", "Enter");
    await page.shot("herdr-core-again");
    for (const key of ["ArrowDown", "ArrowDown", "Enter", "Enter"]) await page.key(key);
    await page.until("asks again for a new device", visible("dialog"), 10);
    await signIn(page, false);
    await wait("SSH login of the new device", 40, () => logins() > before);
    await page.call("Page.navigate", { url: `${PAGE}licenses.txt` });
    await sleep(500);
    const left = await page.eval(kept);
    if (left) bad(`left without "Stay signed in": ${left}`); else ok('nothing left without "Stay signed in"');
  },
};

try {
  await scenarios[kind]();
} catch (e) {
  bad(e.message);
  await Page.last?.shot(`${kind}-failed`).catch(() => {});
}
for (const line of log.filter((line) => /EXCEPTION|^error|Content Security/.test(line))) console.log(`     ${line}`);
writeFileSync(`${OUT}/${kind}-console.log`, log.join("\n"));
console.log(`${kind}: ${failed ? "Failed" : "Passed"} after ${seconds()}; the rest is in ${OUT}`);
chromium.kill();
await new Promise((r) => chromium.on("exit", r));
process.exit(failed ? 1 : 0);
