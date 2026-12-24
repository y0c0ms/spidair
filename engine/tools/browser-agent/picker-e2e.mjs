// End-to-end check of the live view's element picker (protocol 3) on headless Chromium and fixture/picker.html.
// Usage: node picker-e2e.mjs [--fork <browsermcp fork dir>] [--extension <unpacked dir>] [--label <name>] [--out <dir>]
//                            [--width 1200] [--height 800] [--scale 1] [--chromium <binary>] [--profile <dir>] [--identity <file>]
// Same isolation, start-up and cleanup as viewport-e2e.mjs (own process groups, own daemon port and home, /proc poll).
// The run: goto picker.html, viewport W×H, then
//   2. picker off: a view mouse move over the button (baseline frame, picker-off.jpg);
//   3. {v:1,type:"pick",on:true}, a move over the button (highlight frame, picker-hover.jpg);
//   4. mouse down and up (left, clickCount 1) on the button: the page must not get the click (window.__clicks stays 0),
//      and the view gets one `picked` (picked.json); the picker is off after it;
//   5. the picked ref as the browser tool's target: `click <ref>` runs and the page counts it (__clicks 1);
//   6. picker off: a view click on the button reaches the page (__clicks 2).
// Output: --out (default ~/works/browser-quality/picker-<label>): picked.json, the frame JPEGs, report.txt, summary.json,
// daemon.log, chromium.log. Prints PASS/FAIL per check; exits 1 on any FAIL or when anything of the run is left behind.
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { openSync } from "node:fs";
import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import net from "node:net";
import path from "node:path";

import { cleanUpOnEarlyExit, highlight, mcpSdk, serveFixtures, sleep, waitFor } from "./lib.mjs";

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const has = (name) => args.includes(name);
const FORK = path.resolve(flag("--fork", path.join(homedir(), "src", "dev", "browsermcp-view-quality")));
// `ws` is the fork's own dependency (absolute path, no install here)
const WebSocket = createRequire(path.join(FORK, "packages", "mcp", "package.json"))("ws");
const EXTENSION = path.resolve(flag("--extension", path.join(FORK, "apps", "extension", ".output", "chrome-mv3")));
const CHROMIUM = flag("--chromium", "/usr/bin/chromium-browser");
const PROFILE_SRC = path.resolve(flag("--profile", path.join(homedir(), ".config", "spidair", "agent", "browser-agent", "profile")));
const IDENTITY_SRC = path.resolve(flag("--identity", path.join(homedir(), ".browsermcp", "identity.json")));
const LABEL = flag("--label", path.basename(FORK));
const OUT = path.resolve(flag("--out", path.join(homedir(), "build", "browser-quality", `picker-${LABEL}`)));
const NO_VIEWPORT = has("--no-viewport");
const W = Number(flag("--width", "1200"));
const H = Number(flag("--height", "800"));
const S = Number(flag("--scale", "1"));
const SCALE2 = has("--scale2");
const SECONDS = Number(flag("--seconds", "10"));
const OLD_CAP = { width: 1280, height: 800 };
const RELAY_PORTS_BLOCKED = [9009, 9010, 9011, 9012];
const OTHER_DAEMON_JSON = path.join(homedir(), ".browsermcp", "daemon.json");

const lines = [];
const say = (line = "") => {
  lines.push(line);
  console.log(line);
};
const results = [];
function check(name, ok, detail = "") {
  results.push({ name, ok });
  say(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const info = (name, detail) => say(`INFO ${name} — ${detail}`);
const now = () => performance.now();
const sorted = (xs) => [...xs].sort((a, b) => a - b);
const median = (xs) => {
  if (!xs.length) return NaN;
  const s = sorted(xs);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
};
const fmt = (n, digits = 1) => (Number.isFinite(n) ? n.toFixed(digits) : "n/a");
const gitHead = (dir) => {
  try {
    return execFileSync("git", ["-C", dir, "rev-parse", "--short", "HEAD"], { encoding: "utf8" }).trim();
  } catch {
    return "unknown";
  }
};

function processAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error.code === "EPERM";
  }
}
async function readText(file) {
  return readFile(file, "utf8").catch(() => "");
}
async function groupOf(pid) {
  // /proc/<pid>/stat: "pid (comm) state ppid pgrp ..." (comm may contain spaces, so split after the last ')')
  const stat = await readText(`/proc/${pid}/stat`);
  if (!stat) return null;
  const rest = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
  return Number(rest[2]);
}
async function environHas(pid, needle) {
  return (await readText(`/proc/${pid}/environ`)).split("\0").includes(needle);
}
async function cmdlineHas(pid, needle) {
  return (await readText(`/proc/${pid}/cmdline`)).includes(needle);
}
/** The Chrome extension ID of an unpacked extension with a manifest `key`: the first 32 hex of SHA-256, a–p */
function extensionIdFromKey(keyBase64) {
  const hex = createHash("sha256").update(Buffer.from(keyBase64, "base64")).digest("hex").slice(0, 32);
  return [...hex].map((c) => String.fromCharCode(97 + Number.parseInt(c, 16))).join("");
}
async function freePort() {
  for (;;) {
    const server = net.createServer();
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = server.address().port;
    await new Promise((resolve) => server.close(resolve));
    if (port > 1024 && !RELAY_PORTS_BLOCKED.includes(port)) return port;
  }
}
/** A small CDP client over one page's WebSocket */
async function cdpConnect(url) {
  const socket = new WebSocket(url);
  await new Promise((resolve, reject) => {
    socket.once("open", resolve);
    socket.once("error", reject);
  });
  let id = 0;
  const pending = new Map();
  socket.on("message", (data) => {
    const msg = JSON.parse(String(data));
    const waiter = pending.get(msg.id);
    if (!waiter) return;
    pending.delete(msg.id);
    if (msg.error) waiter.reject(new Error(msg.error.message));
    else waiter.resolve(msg.result);
  });
  return {
    send(method, params = {}) {
      const msgId = ++id;
      socket.send(JSON.stringify({ id: msgId, method, params }));
      return new Promise((resolve, reject) => pending.set(msgId, { resolve, reject }));
    },
    close: () => socket.close(),
  };
}

// ---------------------------------------------------------------------------------------------------------------------
const cleanup = { groups: [], daemonPid: null, client: null, ws: null, fixtures: null, tmp: null };
let chromium = null;
let daemon = null;
let exitCode = 1;
const stats = { frames: 0 };

const tmp = await mkdtemp(path.join(tmpdir(), "browser-agent-viewport-e2e-"));
cleanup.tmp = tmp;
cleanUpOnEarlyExit(() => ({ groups: cleanup.groups.map((g) => g.pgid), tmp }));
await chmod(tmp, 0o700);
const home = path.join(tmp, "home");
const profile = path.join(tmp, "profile");
const chromiumLogFile = path.join(tmp, "chromium.log");
const daemonLogFile = path.join(tmp, "daemon.stdout.log");
await mkdir(OUT, { recursive: true });

const otherPid = await readText(OTHER_DAEMON_JSON).then((text) => (text ? JSON.parse(text).pid : null)).catch(() => null);
const otherAliveBefore = otherPid ? processAlive(otherPid) : null;
const forkHead = gitHead(FORK);
const mode = NO_VIEWPORT ? "before (no viewport message)" : `after (viewport ${W}x${H} scale ${S})`;
say(`viewport-e2e: label ${LABEL}, fork ${FORK} @ ${forkHead}, mode ${mode}`);
say(`output: ${OUT}`);

const frames = []; // every frame the view received (metadata; the JPEG bytes only for the decoded length and two samples)
const lastJpeg = { still: null, animated: null };

try {
  // --- Isolation: home, profile copy, ports -----------------------------------------------------------------------------
  await mkdir(home, { mode: 0o700 });
  await copyFile(IDENTITY_SRC, path.join(home, "identity.json"));
  await chmod(path.join(home, "identity.json"), 0o600);
  await cp(PROFILE_SRC, profile, { recursive: true });
  for (const name of await readdir(profile)) {
    if (name.startsWith("Singleton") || name === "DevToolsActivePort") await rm(path.join(profile, name), { force: true });
  }
  const fixturePort = await freePort();
  let port = await freePort();
  while (port === fixturePort) port = await freePort();
  const manifest = JSON.parse(await readFile(path.join(EXTENSION, "manifest.json"), "utf8"));
  const extId = extensionIdFromKey(manifest.key);
  check("extension ID is the self-built one (allowed by the daemon)", extId === "imlplcjlhgpajopdbpbngiadkcmdbgob", extId);
  // The profile registers the extension under the path it was installed from; in the copy (never the original) point it at
  // the build under test, and drop the caches that would keep another build's scripts
  const prefsFile = path.join(profile, "Default", "Preferences");
  const prefs = JSON.parse(await readFile(prefsFile, "utf8"));
  const registration = prefs.extensions?.settings?.[extId];
  if (registration) {
    info("profile registration", `${extId} was at ${registration.path}; the copy points at ${EXTENSION}`);
    registration.path = EXTENSION;
    await writeFile(prefsFile, JSON.stringify(prefs));
  }
  for (const cache of ["Service Worker", "Extension Scripts", "Extension State"]) {
    await rm(path.join(profile, "Default", cache), { recursive: true, force: true });
  }
  const builtBackgroundSha = createHash("sha256").update(await readFile(path.join(EXTENSION, "background.js"))).digest("hex");

  // --- Fixture server and Chromium (its own process group) -------------------------------------------------------------
  cleanup.fixtures = await serveFixtures(fixturePort);
  const pageUrl = (name) => cleanup.fixtures.url(name);
  const chromeArgs = [
    "--headless=new",
    `--user-data-dir=${profile}`,
    `--load-extension=${EXTENSION}`,
    `--disable-extensions-except=${EXTENSION}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--window-size=1280,800",
    // Closed proxy except the fixture and this run's daemon (`<-loopback>` drops the implicit loopback bypass, so the
    // machine-wide daemon's ports 9009–9012 can't be reached either)
    `--proxy-server=http://127.0.0.1:1`,
    `--proxy-bypass-list=<-loopback>;127.0.0.1:${fixturePort};127.0.0.1:${port}`,
    "--remote-debugging-port=0",
    "about:blank",
  ];
  const env = { ...process.env };
  delete env.DISPLAY;
  delete env.WAYLAND_DISPLAY;
  env.TMPDIR = tmp; // Chromium's own socket folder goes with the rest
  const logFd = openSync(chromiumLogFile, "w");
  chromium = spawn(CHROMIUM, chromeArgs, { stdio: ["ignore", logFd, logFd], env, detached: true });
  if (chromium.pid) cleanup.groups.push({ name: "chromium", pgid: chromium.pid });
  const devToolsFile = path.join(profile, "DevToolsActivePort");
  const devPort = await waitFor(async () => (await readText(devToolsFile)).split("\n")[0] || null, 30_000, 100);
  if (!devPort) throw new Error("Chromium didn't open its DevTools port");
  const base = `http://127.0.0.1:${devPort.trim()}`;

  // The popup (an extension page) sets the relay port to this run's daemon and checks the block
  const popupUrl = `chrome-extension://${extId}/popup.html`;
  const popup = await (await fetch(`${base}/json/new?${encodeURIComponent(popupUrl)}`, { method: "PUT" })).json();
  const page = await cdpConnect(popup.webSocketDebuggerUrl);
  const evaluate = async (expression) =>
    (await page.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result?.value;
  const ready = await waitFor(
    async () => (await evaluate("typeof chrome !== 'undefined' && !!(chrome.runtime && chrome.runtime.sendMessage)").catch(() => false)) === true,
    20_000,
    200,
  );
  check("extension popup page loads in headless Chromium", !!ready, popupUrl);
  const servedSha = await evaluate(
    `fetch(chrome.runtime.getURL("background.js")).then((r) => r.arrayBuffer())` +
      `.then((b) => crypto.subtle.digest("SHA-256", b)).then((d) => [...new Uint8Array(d)].map((x) => x.toString(16).padStart(2, "0")).join(""))`,
  );
  check("the loaded extension is the build under test (background.js sha256)", servedSha === builtBackgroundSha, builtBackgroundSha.slice(0, 16));
  for (const relay of [9010, 9011, 9012]) {
    const outcome = await evaluate(
      `fetch("http://127.0.0.1:${relay}/browsermcp/status", { mode: "no-cors", signal: AbortSignal.timeout(2000) })` +
        `.then(() => "reachable", (error) => "blocked:" + error.name)`,
    );
    check(`relay port ${relay} is blocked for the extension (proxy)`, String(outcome).startsWith("blocked"), String(outcome));
    if (outcome === "reachable") throw new Error(`port ${relay} answers the extension: stopping (isolation broken)`);
  }

  // --- This run's daemon (its own process group, its own home and port) ------------------------------------------------
  const daemonEntry = path.join(FORK, "packages", "mcp", "dist", "daemon.js");
  const daemonOut = openSync(daemonLogFile, "w");
  daemon = spawn(process.execPath, [daemonEntry, "--port", String(port)], {
    env: { ...process.env, BROWSER_MCP_HOME: home },
    stdio: ["ignore", daemonOut, daemonOut],
    detached: true,
  });
  cleanup.groups.push({ name: "daemon", pgid: daemon.pid });
  const daemonInfoFile = path.join(home, `daemon-${port}.json`);
  const dinfo = await waitFor(async () => {
    try {
      return JSON.parse(await readFile(daemonInfoFile, "utf8"));
    } catch {
      return null;
    }
  }, 30_000, 100);
  if (!dinfo) throw new Error("the daemon didn't write its daemon-<port>.json");
  cleanup.daemonPid = dinfo.pid;
  cleanup.port = port;
  check("daemon on the run's port (not 9009–9012)", dinfo.port === port && !RELAY_PORTS_BLOCKED.includes(dinfo.port), `port ${dinfo.port}`);

  const relayAnswer = await evaluate(
    `chrome.runtime.sendMessage({ browserControl: "setRelayPort", input: { port: ${port} } }).then((r) => JSON.stringify(r))`,
  );
  check(`extension told to use the run's daemon port ${port}`, typeof relayAnswer === "string" && relayAnswer.includes('"ok":true'), relayAnswer ?? "");
  await fetch(`${base}/json/close/${popup.id}`).catch(() => {});
  page.close();

  // --- MCP session (goto drives the agent's tab; the thin process finds this daemon by its port) -----------------------
  const { Client, StdioClientTransport } = await mcpSdk(FORK);
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(FORK, "packages", "mcp", "dist", "index.js"), "--port", String(port)],
    env: { ...process.env, BROWSER_MCP_HOME: home },
    stderr: "pipe",
  });
  const client = new Client({ name: "viewport-e2e", version: "0.1.0" });
  cleanup.client = client;
  await client.connect(transport);
  const run = async (command) => {
    const result = await client.callTool({ name: "browser", arguments: { commands: command } });
    const text = (result.content ?? []).filter((p) => p.type === "text").map((p) => p.text).join("\n");
    return { isError: !!result.isError, text };
  };

  // --- View socket (protocol 2) ----------------------------------------------------------------------------------------
  const ws = new WebSocket(`ws://127.0.0.1:${port}/view?token=${encodeURIComponent(dinfo.viewToken)}`);
  cleanup.ws = ws;
  const inbox = { hello: [], status: [], frames };
  const picks = [];
  const acks = [];
  const recentJpegs = []; // the last frames' JPEG bytes (for the highlight comparison)
  ws.on("message", (data) => {
    const at = now();
    const recv = Date.now();
    let msg;
    try {
      msg = JSON.parse(String(data));
    } catch {
      return;
    }
    if (msg?.v !== 1 || typeof msg.type !== "string") return;
    if (msg.type === "hello") inbox.hello.push({ at, msg });
    else if (msg.type === "picked") picks.push({ at, msg });
    else if (msg.type === "ack") acks.push({ at, msg });
    else if (msg.type === "status") inbox.status.push({ at, msg });
    else if (msg.type === "frame") {
      const { jpeg, ...meta } = msg;
      const kind = meta.url.includes("article.html") ? (meta.url.includes("still") ? "still" : "animated") : null;
      if (kind) lastJpeg[kind] = jpeg;
      recentJpegs.push({ at, jpeg: jpeg });
      if (recentJpegs.length > 40) recentJpegs.shift();
      frames.push({
        at,
        recv,
        seq: meta.seq,
        url: meta.url,
        tabId: meta.tabId,
        width: meta.width,
        height: meta.height,
        cssWidth: meta.cssWidth ?? null,
        cssHeight: meta.cssHeight ?? null,
        ts: meta.ts,
        bytes: Buffer.byteLength(jpeg, "base64"),
      });
    }
  });
  await new Promise((resolve, reject) => {
    ws.once("open", resolve);
    ws.once("error", () => reject(new Error("view socket refused (port or view token)")));
  });
  const hello = await waitFor(() => inbox.hello[0] ?? null, 5000, 20);
  check("view hello on connect", !!hello, hello ? `protocol ${hello.msg.protocol}` : "no hello");

  const sendView = (message) => ws.send(JSON.stringify({ v: 1, ...message }));
  const waitFrame = (predicate, since, timeoutMs) =>
    waitFor(() => frames.find((f) => f.at >= since && predicate(f)) ?? null, timeoutMs, 5);

  // goto with retries: the extension may still be connecting to this daemon
  async function gotoPage(name) {
    const start = now();
    for (let attempt = 0; attempt < 30; attempt++) {
      const r = await run(`goto ${pageUrl(name)}`);
      if (!r.isError) return { start, text: r.text };
      await sleep(1000);
    }
    return { start, text: null };
  }

  // --- 1. The picker fixture: goto, the viewport, a steady frame --------------------------------------------------------
  const pick0 = await gotoPage("picker.html");
  check("goto the picker fixture (MCP)", !!pick0.text, pick0.text ? pick0.text.split("\n")[0] : "goto failed");
  if (!pick0.text) throw new Error("goto failed: the extension is not connected to this daemon");
  const firstPicker = await waitFrame((f) => f.url.includes("picker.html"), pick0.start, 15_000);
  check("first frame of the picker page", !!firstPicker, firstPicker ? `${fmt(firstPicker.at - pick0.start)} ms after the goto; ${firstPicker.width}x${firstPicker.height}` : "no frame");
  if (!firstPicker) throw new Error("no frame of the picker page");
  // The goto's own tail can change the tab's size after the first frame (viewport-e2e waits the same way): wait until steady
  const steadyPicker = await waitFor(() => {
    const last = frames.at(-1);
    const changed = frames.findLast((f) => f.width !== last.width || f.height !== last.height);
    return now() - (changed?.at ?? 0) >= 1500;
  }, 8_000, 100);
  info("size steady before the viewport", steadyPicker ? `${frames.at(-1).width}x${frames.at(-1).height}` : "not steady after 8 s");
  const pickerSince = now();
  sendView({ type: "viewport", width: W, height: H, scale: S });
  let sized = await waitFrame((f) => f.at >= pickerSince && f.width === W && f.height === H, pickerSince, 4_000);
  if (!sized) {
    // A static page may send no frame for the resize: a reload paints it again (as viewport-e2e's still page does)
    info("viewport", "no frame of the new size after 4 s on the static page: reload");
    await run("reload");
    sized = await waitFrame((f) => f.at >= pickerSince && f.width === W && f.height === H && f.url.includes("picker.html"), pickerSince, 8_000);
  }
  await sleep(500);
  const size = frames.at(-1);
  check(`viewport ${W}x${H} scale ${S} in force on the picker page (frame size)`, !!sized && size.width === W && size.height === H,
    `last frame ${size.width}x${size.height}, css ${size.cssWidth}x${size.cssHeight}`);
  const geometry = await run(`eval "() => 'rect=' + JSON.stringify(document.querySelector('form#search-form button').getBoundingClientRect()) + ' inner=' + innerWidth + 'x' + innerHeight + ' dpr=' + devicePixelRatio"`);
  info("button geometry (eval)", geometry.text.split("\n").filter((l) => /rect=/.test(l)).join(" ").slice(0, 300) || geometry.text.slice(0, 300));

  const BUTTON = { x: 600, y: 330 }; // the centre of form#search-form button.pure-button (fixture/picker.html)
  const sendMouse = (action, id) =>
    sendView({ type: "mouse", action, x: BUTTON.x, y: BUTTON.y, button: action === "move" ? "none" : "left",
      clickCount: action === "move" ? 0 : 1, modifiers: 0, ...(id ? { id } : {}) });
  const ackOf = (id) => waitFor(() => acks.find((a) => a.msg.id === id) ?? null, 5_000, 20);
  // A viewer's first input takes the agent over (the view's "user took control"): the view's resume gives it back, before a tool command
  const resume = async () => {
    sendView({ type: "resume" });
    await sleep(200);
  };
  const pageClicks = async () => {
    await resume();
    const r = await run(`eval "() => 'clicks=' + (window.__clicks || 0)"`);
    const m = /clicks=(\d+)/.exec(r.text);
    return m ? Number(m[1]) : NaN;
  };
  const jpegAfter = (since) => recentJpegs.find((x) => x.at >= since)?.jpeg ?? recentJpegs.at(-1)?.jpeg ?? null;
  const saveJpeg = async (name, jpeg) => {
    if (jpeg) await writeFile(path.join(OUT, name), Buffer.from(jpeg, "base64")).catch(() => {});
  };

  // --- 2. Picker off: the move over the button (baseline frame) -------------------------------------------------------
  const baseSince = now();
  sendMouse("move");
  await sleep(800);
  const off = jpegAfter(baseSince);
  await saveJpeg("picker-off.jpg", off);
  info("picker off", "move over the button sent; baseline frame saved (picker-off.jpg)");

  // --- 3. Picker on: the highlight -------------------------------------------------------------------------------------
  const clicksBefore = await pageClicks();
  sendView({ type: "pick", on: true });
  await sleep(300);
  const hoverSince = now();
  sendMouse("move");
  await sleep(800);
  const hover = highlight(recentJpegs, hoverSince, off);
  await saveJpeg("picker-hover.jpg", hover.jpeg);
  check("picker on: a move over the button changes the picture (highlight saved)", hover.ok,
    hover.ok ? "picker-hover.jpg" : hover.jpeg ? "the frame is the same as picker-off.jpg" : "no frame");

  // --- 4. Picker on: press and release on the button: the page must not get the click, the view gets `picked` -----------
  const picksBefore = picks.length;
  sendMouse("down", 101);
  const ackDown = await ackOf(101);
  sendMouse("up", 102);
  const ackUp = await ackOf(102);
  const pickedEvent = await waitFor(() => (picks.length > picksBefore ? picks.at(-1) : null), 4_000, 20);
  check("press and release on the button: the view's ack for both", !!ackDown && !!ackUp,
    `down ${ackDown ? (ackDown.msg.ok ? "ok" : `error ${ackDown.msg.error}`) : "no ack"}, up ${ackUp ? (ackUp.msg.ok ? "ok" : `error ${ackUp.msg.error}`) : "no ack"}`);
  check("the view got one picked event", !!pickedEvent && picks.length === picksBefore + 1, pickedEvent ? JSON.stringify(pickedEvent.msg) : "none");
  const pickedMsg = pickedEvent?.msg ?? null;
  if (pickedMsg) await writeFile(path.join(OUT, "picked.json"), JSON.stringify(pickedMsg, null, 2) + "\n");
  check("picked: ref is the button's getByRole locator", pickedMsg?.ref === "getByRole('button', { name: 'Search' })", pickedMsg ? `ref ${pickedMsg.ref}` : "");
  // CSS_PATH_FUNCTION ends the path at the first element with a unique id: the form's id, not the form's tag (the protocol's doc example says form#search-form)
  check("picked: css is the button's path from the form's id", pickedMsg?.css === "#search-form > button.pure-button", pickedMsg ? `css ${pickedMsg.css}` : "");
  await sleep(500);
  const clicksAfterPick = await pageClicks();
  check("the page did not receive the picker's click (window.__clicks stays 0)", clicksAfterPick === 0 && clicksBefore === 0,
    `before ${clicksBefore}, after the press/release ${clicksAfterPick}`);
  const afterSince = now();
  await sleep(600);
  await saveJpeg("picker-after-pick.jpg", jpegAfter(afterSince));

  // --- 5. The ref as the browser tool's target --------------------------------------------------------------------------
  if (pickedMsg?.ref) {
    await resume();
    const r = await run(`click ${pickedMsg.ref}`);
    check("browser tool: click <ref> targets the picked element", !r.isError, r.text.split("\n")[0].slice(0, 200));
    await sleep(400);
    const clicksByRef = await pageClicks();
    check("browser tool: the ref's click reached the page (__clicks 1)", clicksByRef === 1, `__clicks ${clicksByRef}`);
  } else {
    check("browser tool: click <ref> targets the picked element", false, "no ref in the picked event");
  }

  // --- 6. Picker off: a view click on the button reaches the page -------------------------------------------------------
  sendMouse("down", 201);
  const offDown = await ackOf(201);
  sendMouse("up", 202);
  await ackOf(202);
  await sleep(400);
  const clicksPickerOff = await pageClicks();
  check("picker off: a view click reaches the page (__clicks 2)", clicksPickerOff === 2 && !!offDown?.msg.ok, `__clicks ${clicksPickerOff}`);
  info("picks received in this run", `${picks.length}: ${picks.map((p) => JSON.stringify(p.msg)).join("; ")}`);

} catch (error) {
  check("run completed", false, error instanceof Error ? error.message : String(error));
} finally {
  // --- Cleanup: only what this run started -------------------------------------------------------------------------------
  try {
    cleanup.ws?.close();
  } catch {}
  await cleanup.client?.close().catch(() => {});
  // Each started process leads its own group (detached): signal the recorded groups. Never the script's own group
  const ownGroup = await groupOf(process.pid);
  const groups = cleanup.groups.filter((g) => g.pgid && g.pgid !== ownGroup);
  for (const g of groups) {
    try {
      process.kill(-g.pgid, "SIGTERM");
    } catch {}
  }
  // Poll /proc: anything of this run still around (its group, its home in the environment, its temp dir in the command line)
  const leftoversNow = async () => {
    const found = [];
    for (const name of await readdir("/proc").catch(() => [])) {
      if (!/^\d+$/.test(name)) continue;
      const pid = Number(name);
      if (pid === process.pid) continue;
      const pgid = await groupOf(pid);
      const byGroup = groups.some((g) => g.pgid === pgid);
      if (byGroup || (await environHas(pid, `BROWSER_MCP_HOME=${home}`)) || (await cmdlineHas(pid, tmp))) found.push(pid);
    }
    return found;
  };
  const leftover = await waitFor(async () => ((await leftoversNow()).length === 0 ? [] : null), 10_000, 200);
  let remaining = leftover ? [] : await leftoversNow();
  const leftoverDescr = async (pids) =>
    Promise.all(pids.map(async (pid) => `pid ${pid} (group ${await groupOf(pid)}): ${(await readText(`/proc/${pid}/cmdline`)).split("\0")[0]}`));
  const leftoversAfterTerm = await leftoverDescr(remaining);
  if (remaining.length) {
    // Only the recorded groups, and only if SIGTERM didn't end them
    for (const g of groups) {
      try {
        process.kill(-g.pgid, "SIGKILL");
      } catch {}
    }
    await sleep(1000);
    remaining = await leftoversNow();
  }
  const leftoverFinal = await leftoverDescr(remaining);
  if (leftoversAfterTerm.length) say(`leftover after SIGTERM: ${leftoversAfterTerm.join("; ")}`);
  if (remaining.length) say(`leftover after SIGKILL: ${leftoverFinal.join("; ")}`);
  await cleanup.fixtures?.close?.();
  // The run's own logs go to the output directory before its temp dir is removed
  await copyFile(path.join(home, `daemon-${cleanup.port ?? 0}.log`), path.join(OUT, "daemon.log")).catch(() => {});
  await copyFile(chromiumLogFile, path.join(OUT, "chromium.log")).catch(() => {});
  await rm(tmp, { recursive: true, force: true });
  const otherAliveAfter = otherPid ? processAlive(otherPid) : null;
  check("this run's daemon and Chromium are gone", remaining.length === 0, `leftovers after SIGTERM ${leftoversAfterTerm.length}, after SIGKILL ${leftoverFinal.length}`);
  check("the machine-wide daemon was not touched", otherPid === null || otherAliveBefore === otherAliveAfter, otherPid ? `pid ${otherPid} ${otherAliveAfter ? "alive" : "gone"}` : "not found before the run");
  exitCode = results.every((r) => r.ok) ? 0 : 1;

  // --- Output ------------------------------------------------------------------------------------------------------------
  const a = stats.animated;
  const summary = {
    label: LABEL,
    fork: FORK,
    forkHead,
    mode,
    viewport: NO_VIEWPORT ? null : { width: W, height: H, scale: S },
    firstFrameStaticMs: stats.firstFrameStillMs,
    firstFrameAnimatedMs: stats.firstFrameAnimatedMs,
    preViewportSize: stats.preViewportSize,
    animated: a ?? null,
    checks: results,
  };
  await writeFile(path.join(OUT, "summary.json"), JSON.stringify(summary, null, 2) + "\n");
  await writeFile(
    path.join(OUT, "frames.jsonl"),
    frames.map((f) => JSON.stringify({ ...f, at: undefined })).join("\n") + "\n",
  );
  if (a) {
    say(`SUMMARY ${LABEL} ${NO_VIEWPORT ? "no-viewport" : `${W}x${H}@${S}`}: size ${a.sizes}; first frame static ${fmt(stats.firstFrameStillMs)} ms, animated ${fmt(stats.firstFrameAnimatedMs)} ms`);
    say(`SUMMARY ${LABEL}: bytes/frame min ${fmt(a.bytes.min, 0)} median ${fmt(a.bytes.median, 0)} max ${fmt(a.bytes.max, 0)} (mean ${fmt(a.bytes.mean, 0)}); ${fmt(a.kbPerSecond, 0)} KB/s`);
    say(`SUMMARY ${LABEL}: fps ${fmt(a.fps)} over ${fmt(a.seconds, 1)} s (${a.frames} frames), max gap ${fmt(a.maxGapMs)} ms, median gap ${fmt(a.medianGapMs)} ms`);
    say(`SUMMARY ${LABEL}: arrival age (arrival − extension ts) median ${fmt(a.arrivalAgeMs.median)} ms, max ${fmt(a.arrivalAgeMs.max)} ms`);
  }
  say(`SUMMARY ${LABEL}: checks ${results.filter((r) => r.ok).length}/${results.length} pass`);
  await writeFile(path.join(OUT, "report.txt"), lines.join("\n") + "\n");
  const failed = results.filter((r) => !r.ok).length;
  say(failed === 0 ? `VIEWPORT-E2E OK (${results.length} checks)` : `VIEWPORT-E2E FAILED (${failed} of ${results.length})`);
  await writeFile(path.join(OUT, "report.txt"), lines.join("\n") + "\n");
  process.exit(exitCode);
}
