// The part of run.sh in the browser: signs in, connects, types, and comes back. Chromium is driven
// over its DevTools protocol, so this needs no packages.
import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";

const { PAGE, TMP, CONFIG, OUT } = process.env;
const started = performance.now();
const seconds = (since = started) => `${((performance.now() - since) / 1000).toFixed(1)} s`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failed = false;
const ok = (what) => console.log(`ok   ${what}`);
const bad = (what) => { failed = true; console.log(`BAD  ${what}`); };

const chromium = spawn("chromium", ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${TMP}/chromium`,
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
    const page = new Page();
    Object.assign(page, { id, next: 1, waiting: new Map(), ws: new WebSocket(webSocketDebuggerUrl) });
    await new Promise((r) => { page.ws.onopen = r; });
    page.ws.onmessage = ({ data }) => {
      const m = JSON.parse(data);
      if (m.id) { page.waiting.get(m.id)?.(m); page.waiting.delete(m.id); }
      if (m.method === "Runtime.consoleAPICalled") log.push(m.params.args.map((a) => a.value).join(" "));
      if (m.method === "Runtime.exceptionThrown") log.push(`EXCEPTION ${m.params.exceptionDetails.exception?.description}`);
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
      if (performance.now() - since > limit * 1000) { await this.shot("failed").catch(() => {}); throw new Error(`${what}: not after ${limit} s`); }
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
const visible = (id) => `!!document.getElementById(${JSON.stringify(id)})?.checkVisibility()`;
const logins = () => (readFileSync(`${OUT}/sshd.log`, "utf8").match(/Accepted publickey/g) ?? []).length;
async function wait(what, limit, done) {
  const since = performance.now();
  while (!done()) {
    if (performance.now() - since > limit * 1000) { bad(`${what}: not after ${limit} s`); return; }
    await sleep(20);
  }
  ok(`${what}: ${seconds(since)}`);
}
// The shell makes a file, so what is typed gets there.
async function typed(page, what, limit, before = "") {
  const file = `${TMP}/typed`;
  rmSync(file, { force: true });
  await page.type(`${before}touch ${file}\n`);
  await wait(what, limit, () => existsSync(file));
}
async function signIn(remember, kind) {
  const page = await Page.open(PAGE);
  await page.until("page", "document.body?.dataset.ready");
  await page.eval(`document.getElementById("remember").checked = ${remember}; document.getElementById("join-button").click()`);
  const link = await page.until("login link", `${visible("login")} && document.getElementById("login-link").href`, 15);
  await page.shot("login");
  execFileSync("headscale", ["-c", CONFIG, "auth", "register", "--auth-id", link.split("/").pop(), "--user", "test"], { stdio: "ignore" });
  await page.until("devices", `${visible("server")} && document.querySelector("#device-ip option")?.textContent`);
  // Other pages, also those of earlier visits, are no computers to connect to.
  const listed = await page.eval(`document.getElementById("device-ip").textContent`);
  if (/^server · [\d.]+$/.test(listed)) ok(`listed: ${listed}`); else bad(`listed: ${listed}`);
  await page.eval(`{ const f = document.getElementById("server").elements; f.user.value = ${JSON.stringify(userInfo().username)};
    f.kind.value = ${JSON.stringify(kind)}; f.key.value = ${JSON.stringify(readFileSync(`${TMP}/user`, "utf8"))}; }`);
  await page.shot("server");
  const before = logins();
  await page.eval(`document.getElementById("connect").click()`);
  await wait("SSH login", 40, () => logins() > before);
  return page;
}

try {
  let page = await signIn(true, "rex");
  await page.settled(20);
  await page.key("Enter");
  await page.settled(20);
  await typed(page, "shell", 10);
  await page.shot("shell");
  await page.type("clear\n");
  const { shows: empty } = await page.settled(20);
  await page.type("seq 100000\n");
  const { after } = await page.settled(60);
  await page.shot("output");
  await page.type("clear\n");
  if ((await page.settled(20)).shows === empty) ok(`100,000 lines shown: ${after}`); else bad("another screen after 100,000 lines");
  ok(await page.eval(`document.getElementById("status").textContent`));

  // Another tab must not be the same device.
  const second = await Page.open(PAGE);
  await second.until("second tab refuses", `document.getElementById("network").textContent.includes("another tab")`);
  await second.close();

  const before = logins();
  await page.call("Page.reload");
  await wait("SSH login after a reload, without signing in", 40, () => logins() > before);
  const saved = await page.eval("Object.keys(localStorage).sort().join()");
  if (saved.includes("pico-term.files")) ok(`kept: ${saved}`); else bad(`kept only ${saved}`);
  await page.eval(`window.confirm = () => true; document.getElementById("forget").click()`);
  await sleep(1500);
  const left = await page.eval("Object.keys(localStorage).filter((k) => k !== 'tailfeather.wg-timestamp-floor').join()");
  if (left) bad(`left after signing out: ${left}`); else ok("nothing left after signing out");
  await page.close();
  await sleep(500);

  page = await signIn(false, "herdr-core");
  await page.settled(20);
  await page.shot("herdr-list");
  await page.key("Enter");
  await page.settled(20);
  await typed(page, "shell of herdr-core", 10);
  await page.shot("herdr");
  await page.call("Page.navigate", { url: `${PAGE}licenses.txt` });
  await sleep(500);
  const rest = await page.eval("Object.keys(localStorage).filter((k) => k !== 'tailfeather.wg-timestamp-floor').join()");
  if (rest) bad(`left without "Stay signed in": ${rest}`); else ok('nothing left without "Stay signed in"');
} catch (e) {
  bad(e.message);
}
for (const line of log.filter((line) => /EXCEPTION|^error|Content Security/.test(line))) console.log(`     ${line}`);
writeFileSync(`${OUT}/browser.log`, log.join("\n"));
console.log(`${failed ? "Failed" : "Passed"} after ${seconds()}; the rest is in ${OUT}`);
chromium.kill();
await new Promise((r) => chromium.on("exit", r));
process.exit(failed ? 1 : 0);
