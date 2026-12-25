// End-to-end measurement of the live view's viewport and frames on a headless Chromium and a local fixture page.
// Usage: node viewport-e2e.mjs [--fork <browsermcp fork dir>] [--extension <unpacked dir>] [--label <name>] [--out <dir>]
//                              [--width 1200] [--height 800] [--scale 1] [--scale2] [--no-viewport] [--seconds 10]
//                              [--chromium <binary>] [--profile <dedicated profile>] [--identity <identity.json>]
// Defaults: the fork is ~/src/dev/browsermcp-view-quality (after, viewport sent); --no-viewport is the BEFORE build's run
// (ac4e284: no viewport message exists, frames are JPEG quality 60 at most 1280×800). The output goes to --out
// (default ~/works/browser-quality/viewport-<label>), never into the repo.
//
// What it does (Node 24, no npm deps; `ws` and the MCP SDK come from the fork's node_modules):
//   1. Isolation, as in input-e2e.mjs: a temp BROWSER_MCP_HOME (the pairing identity only), a copy of the dedicated profile
//      (its registration is pointed at the build under test), a closed proxy for everything but the fixture and this run's
//      daemon, and the daemon on its own --port. Only the processes the script started are signalled, by their process group.
//   2. Starts the fixture server, the daemon (`node <fork>/packages/mcp/dist/daemon.js --port <p>`, detached, its own group),
//      and headless Chromium with the unpacked extension (--headless=new, detached, its own group). Opens WS /view with the
//      daemon's viewToken and waits for hello.
//   3. Static text page: goto article.html?still (the same page with the moving box stopped) → time to first frame.
//   4. Animated page: goto article.html (the box moves, CSS animation). Once its size is steady, sends
//      {v:1,type:"viewport",width,height,scale} and checks that 20 consecutive frames have frame.width/height equal to the
//      viewport in device pixels and cssWidth/cssHeight equal to the same W×H (device scale 1 for every scale: the wire scale is treated as 1; --scale2 repeats it at 2400×1600, scale 2).
//      Then for --seconds: frames per second, max gap between frames, bytes per frame (decoded JPEG length: min / median /
//      max) and the frame's age on arrival (`ts` is the extension's relay time, so arrival − ts covers the extension's relay
//      and the WebSocket, not Chromium's encode). Finally: does the viewport survive a reload and a goto?
//   5. Cleanup: SIGTERM to the recorded process groups, poll /proc for anything still running (by group, by the run's
//      BROWSER_MCP_HOME and by the temp dir in the command line), SIGKILL only the recorded groups if something stays.
// Prints PASS/FAIL per check and SUMMARY lines; writes summary.json, frames.jsonl, report.txt and the sample JPEGs to --out.
// Exits 1 on any FAIL, or when anything of the run is left behind.
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { openSync } from "node:fs";
import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import net from "node:net";
import path from "node:path";

import { cleanUpOnEarlyExit, mcpSdk, serveFixtures, sizeAfter, sleep, waitFor } from "./lib.mjs";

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
const OUT = path.resolve(flag("--out", path.join(homedir(), "build", "browser-quality", `viewport-${LABEL}`)));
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
    else if (msg.type === "status") inbox.status.push({ at, msg });
    else if (msg.type === "frame") {
      const { jpeg, ...meta } = msg;
      const kind = meta.url.includes("article.html") ? (meta.url.includes("still") ? "still" : "animated") : null;
      if (kind) lastJpeg[kind] = jpeg;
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

  // --- 1. Static text page: time to first frame -------------------------------------------------------------------------
  const still = await gotoPage("article.html?still");
  check("goto the static text page (MCP)", !!still.text, still.text ? still.text.split("\n")[0] : "goto failed");
  if (!still.text) throw new Error("goto failed: the extension is not connected to this daemon");
  let firstStill = await waitFrame((f) => f.url.includes("article.html"), still.start, 3_000);
  let firstStillFrom = still.start;
  let repainted = false;
  if (!firstStill) {
    // A static page can paint without a screencast frame: a reload paints it again (as input-e2e does). Reported
    repainted = true;
    firstStillFrom = now();
    await run("reload");
    firstStill = await waitFrame((f) => f.url.includes("article.html"), firstStillFrom, 10_000);
  }
  stats.firstFrameStillMs = firstStill ? firstStill.at - firstStillFrom : NaN;
  check("time to first frame, static text page", !!firstStill, firstStill
    ? `${fmt(stats.firstFrameStillMs)} ms after the goto${repainted ? " (after a reload: the navigation's paint sent no frame)" : ""}; ${firstStill.width}x${firstStill.height} device px, css ${firstStill.cssWidth}x${firstStill.cssHeight}`
    : "no frame");
  stats.preViewportSize = firstStill ? `${firstStill.width}x${firstStill.height}` : "n/a";
  info("size before any viewport message", stats.preViewportSize);

  // --- 2. Animated page: the viewport goes here (the box moves, so frames keep coming for the 20-frame check) -------------
  let applied = null; // the viewport in force
  async function viewportCheck(w, h, s) {
    // Device scale is 1 always (0f466af, 003e9e6): the frame and the CSS size are both the viewport's W x H, whatever the wire scale
    const css = { width: w, height: h };
    const since = now();
    sendView({ type: "viewport", width: w, height: h, scale: s });
    const first = await waitFrame((f) => f.width === w && f.height === h, since, 8_000);
    if (!first) {
      check(`viewport ${w}x${h} scale ${s}: frames of that size arrive`, false, `none in 8 s; sizes seen after it: ${[...new Set(frames.filter((f) => f.at >= since).map((f) => `${f.width}x${f.height}`))].join(" ") || "none"}`);
      return null;
    }
    applied = { width: w, height: h, scale: s };
    const idx = frames.indexOf(first);
    await waitFor(() => (frames.length >= idx + 20 ? true : null), 5_000, 10);
    const run20 = frames.slice(idx, idx + 20);
    const sizeBad = run20.filter((f) => f.width !== w || f.height !== h);
    const cssBad = run20.filter((f) => f.cssWidth !== css.width || f.cssHeight !== css.height);
    const before = frames.filter((f) => f.at >= since && f.at < first.at);
    check(`frame size ${w}x${h} device px for 20 consecutive frames (viewport scale ${s})`, run20.length === 20 && sizeBad.length === 0,
      `${run20.length} frames checked; ${sizeBad.length} wrong; first matching frame ${fmt(first.at - since)} ms after the viewport message, ${before.length} frames of the old size before it`);
    check(`frame css size ${css.width}x${css.height} (DSF 1: = ${w} x ${h}) for the same 20 frames`, run20.length === 20 && cssBad.length === 0,
      cssBad.length ? `${cssBad.length} wrong, e.g. ${cssBad[0].cssWidth}x${cssBad[0].cssHeight}` : `${run20[0]?.cssWidth}x${run20[0]?.cssHeight}`);
    return { first, idx };
  }

  const animatedGoto = await gotoPage("article.html");
  check("goto the animated text page (MCP)", !!animatedGoto.text, animatedGoto.text ? animatedGoto.text.split("\n")[0] : "goto failed");
  const firstAnimated = await waitFrame((f) => f.url.includes("article.html") && !f.url.includes("still"), animatedGoto.start, 15_000);
  stats.firstFrameAnimatedMs = firstAnimated ? firstAnimated.at - animatedGoto.start : NaN;
  check("first frame of the animated page", !!firstAnimated, firstAnimated ? `${fmt(stats.firstFrameAnimatedMs)} ms after the goto was sent; ${firstAnimated.width}x${firstAnimated.height}` : "no frame");
  if (!firstAnimated) throw new Error("no frame of the animated page");
  info("size of the animated page before any viewport message", `${firstAnimated.width}x${firstAnimated.height}`);

  // The goto's own tail (Playwright's goto with waitUntil "commit") can reset the tab's device metrics a moment after the
  // first frame. Wait until the frame size has been steady for 1.5 s, so the viewport below isn't undone by it
  // (the reset itself is measured by the navigation checks at the end)
  const steady = await waitFor(() => {
    const last = frames.at(-1);
    const changed = frames.findLast((f) => f.width !== last.width || f.height !== last.height);
    return now() - (changed?.at ?? 0) >= 1500;
  }, 6_000, 100);
  info("size steady before the viewport", steady ? `${frames.at(-1).width}x${frames.at(-1).height}` : "not steady after 6 s");

  if (NO_VIEWPORT) {
    info("viewport", "not sent (before build: the message doesn't exist)");
  } else {
    const v1 = await viewportCheck(W, H, S);
    if (v1) await writeFile(path.join(OUT, `animated-first-${W}x${H}-s${S}.jpg`), Buffer.from(lastJpeg.animated, "base64")).catch(() => {});
  }

  // --- 3. Measurement window on the animated page: fps, gaps, bytes, arrival age ----------------------------------------
  const windowStart = now();
  await sleep(SECONDS * 1000);
  const windowEnd = now();
  const win = frames.filter((f) => f.at >= windowStart && f.at <= windowEnd && f.url.includes("article.html") && !f.url.includes("still"));
  const seconds = (windowEnd - windowStart) / 1000;
  const fps = win.length / seconds;
  const gaps = [];
  for (let i = 1; i < win.length; i++) gaps.push(win[i].at - win[i - 1].at);
  const maxGap = gaps.length ? Math.max(...gaps) : NaN;
  const bytes = win.map((f) => f.bytes);
  const ages = win.map((f) => f.recv - f.ts);
  const buckets = new Map();
  for (const f of win) {
    const sec = Math.floor((f.at - windowStart) / 1000);
    buckets.set(sec, (buckets.get(sec) ?? 0) + 1);
  }
  const everySecond = Array.from({ length: Math.floor(seconds) }, (_, s) => buckets.get(s) ?? 0).every((n) => n > 0);
  const sizes = new Map();
  for (const f of win) sizes.set(`${f.width}x${f.height}`, (sizes.get(`${f.width}x${f.height}`) ?? 0) + 1);
  const sizeText = [...sizes.entries()].map(([k, n]) => `${k}×${n}`).join(" ");
  if (NO_VIEWPORT) {
    check("animated frames within the old 1280x800 cap", win.length > 0 && win.every((f) => f.width <= OLD_CAP.width && f.height <= OLD_CAP.height), sizeText);
  } else {
    check(`animated frames all ${W}x${H} device px (the viewport in force)`, win.length > 0 && win.every((f) => f.width === W && f.height === H), sizeText);
  }
  check("frames arrive during every second of the animation", everySecond, [...buckets.entries()].sort((a, b) => a[0] - b[0]).map(([s, n]) => `${s}s:${n}`).join(" "));
  if (lastJpeg.animated) await writeFile(path.join(OUT, `animated-${NO_VIEWPORT ? "before" : `${W}x${H}-s${S}`}-last.jpg`), Buffer.from(lastJpeg.animated, "base64"));
  stats.animated = {
    seconds,
    frames: win.length,
    fps,
    maxGapMs: maxGap,
    medianGapMs: median(gaps),
    bytes: { min: Math.min(...bytes), median: median(bytes), max: Math.max(...bytes), mean: bytes.reduce((a, b) => a + b, 0) / bytes.length },
    kbPerSecond: bytes.reduce((a, b) => a + b, 0) / 1024 / seconds,
    arrivalAgeMs: { median: median(ages), max: Math.max(...ages) },
    sizes: sizeText,
    perSecond: [...buckets.entries()].sort((a, b) => a[0] - b[0]),
  };

  // --- 4. Optional second viewport: 2400x1600 at scale 2, on the animated page -------------------------------------------
  if (SCALE2 && !NO_VIEWPORT) {
    const v2 = await viewportCheck(2400, 1600, 2);
    if (v2) await writeFile(path.join(OUT, "animated-2400x1600-s2-last.jpg"), Buffer.from(lastJpeg.animated, "base64")).catch(() => {});
  }

  // --- 5. Does the viewport survive navigation? (viewport mode only) The frame after a reload and after a goto must keep it
  if (applied) {
    const survives = async (label, action, url, samePage) => {
      const f = await sizeAfter(frames, action, (x) => x.url.includes(url), { samePage });
      check(`viewport ${applied.width}x${applied.height} survives ${label}: the frame after it is ${applied.width}x${applied.height}`,
        !!f && f.width === applied.width && f.height === applied.height, f ? `${f.width}x${f.height}` : "no frame");
    };
    await survives("a reload", () => run("reload"), "article.html", true);
    await survives("a goto", () => run(`goto ${pageUrl("article.html?still")}`), "still", false);
  }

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
