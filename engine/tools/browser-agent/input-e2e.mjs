// End-to-end check of the live view's input (protocol 2) on a headless Chromium and a local fixture page.
// Usage: node input-e2e.mjs [--fork <browsermcp-fork dir>] [--extension <unpacked dir>] [--chromium <binary>]
//                          [--profile <dedicated profile>] [--identity <identity.json>] [--clicks 20] [--fps-seconds 10]
// Defaults: the fork is ~/src/dev/browsermcp-view-w1 (its built extension and dist/ are used as they are).
//
// What it does (Node 24, no npm deps; `ws` comes from the fork's node_modules):
//   1. Isolation. Everything lives in a fresh temp dir: BROWSER_MCP_HOME (a copy of the pairing identity only), a copy of
//      the dedicated profile (never the profile itself). The daemon runs with `--port <free port>`, so it never
//      touches RELAY_PORTS. The extension is told that port (relayPort, via its popup's setRelayPort message), and Chromium's
//      proxy is a closed port except for the fixture and that daemon port, so the extension can't reach the machine-wide daemon.
//      The script checks that with a fetch from the popup. It never kills a process it didn't start.
//      In the copy, the profile's registration of the extension is pointed at the build under test, and its service-worker
//      and extension script caches are dropped (both would otherwise keep another checkout's build). Pages outside the run
//      (the internet) can't load through that proxy, so the browser is sealed to the fixture for the run.
//   2. Starts the fixture server (127.0.0.1, random port), the daemon (through the fork's MCP server, `--port`) and Chromium
//      (--headless=new, the built extension via --load-extension). It kills only the PIDs it started, with SIGTERM.
//   3. Runs the checks: goto (MCP), view hello/status/frame (WS /view with the view token), click ×N (protocol 2 mouse
//      down/up, measured send→ack and ack→the frame showing the effect), takeover (status reason "user"), resume, text,
//      Backspace, Enter, reads through MCP after resume, then the animated fixture for frame rate and max gap.
// Prints PASS/FAIL per check and the numbers. Exits 1 on any FAIL, and when cleanup leaves a process behind.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { openSync } from "node:fs";
import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir, tmpdir } from "node:os";
import net from "node:net";
import path from "node:path";

import { cleanUpOnEarlyExit, mcpSdk, serveFixtures, sleep, waitFor } from "./lib.mjs";

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const FORK = path.resolve(flag("--fork", path.join(homedir(), "src", "dev", "browsermcp-view-w1")));
// `ws` is the fork's own dependency (absolute path, no install here)
const WebSocket = createRequire(path.join(FORK, "packages", "mcp", "package.json"))("ws");
const EXTENSION = path.resolve(flag("--extension", path.join(FORK, "apps", "extension", ".output", "chrome-mv3")));
const CHROMIUM = flag("--chromium", "/usr/bin/chromium-browser");
const PROFILE_SRC = path.resolve(flag("--profile", path.join(homedir(), ".config", "spidair", "agent", "browser-agent", "profile")));
const IDENTITY_SRC = path.resolve(flag("--identity", path.join(homedir(), ".browsermcp", "identity.json")));
const CLICKS = Number(flag("--clicks", "20"));
const FPS_SECONDS = Number(flag("--fps-seconds", "10"));
// The machine-wide daemon is never touched: only its pid is read, to check it still runs at the end
const OTHER_DAEMON_JSON = path.join(homedir(), ".browsermcp", "daemon.json");
const RELAY_PORTS_BLOCKED = [9009, 9010, 9011, 9012];

const results = [];
function check(name, ok, detail = "") {
  results.push({ name, ok });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const now = () => performance.now();
const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  const m = Math.floor(s.length / 2);
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
};
const fmt = (n) => (Number.isFinite(n) ? n.toFixed(1) : "n/a");

function processAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error.code === "EPERM";
  }
}
async function waitGone(pid, timeoutMs) {
  return !!(await waitFor(() => !processAlive(pid), timeoutMs, 100));
}
async function environHas(pid, needle) {
  try {
    return (await readFile(`/proc/${pid}/environ`, "utf8")).split("\0").includes(needle);
  } catch {
    return false;
  }
}
async function cmdlineHas(pid, needle) {
  try {
    return (await readFile(`/proc/${pid}/cmdline`, "utf8")).includes(needle);
  } catch {
    return false;
  }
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
// Fixed layout of fixture/input.html (CSS px, see the page's comment)
const BUTTON = { x: 200, y: 130 }; // centre of #go: left 100 + 200/2, top 100 + 60/2
const FIELD = { x: 250, y: 220 }; // centre of #name: left 100 + 300/2, top 200 + 40/2

const cleanup = { chromiumPid: null, daemonPid: null, client: null, transport: null, fixtures: null, ws: null, tmp: null };
let chromium = null;
let exitCode = 1;
let stats = {};

const tmp = await mkdtemp(path.join(tmpdir(), "browser-agent-input-e2e-"));
cleanup.tmp = tmp;
cleanUpOnEarlyExit(() => ({ groups: [cleanup.chromiumPid, cleanup.daemonPid].filter(Boolean), tmp }));
await chmod(tmp, 0o700);
const home = path.join(tmp, "home");
const profile = path.join(tmp, "profile");
const chromiumLogFile = path.join(tmp, "chromium.log");

const otherPid = await readFile(OTHER_DAEMON_JSON, "utf8")
  .then((text) => JSON.parse(text).pid)
  .catch(() => null);
const otherAliveBefore = otherPid ? processAlive(otherPid) : null;

try {
  // --- Isolation: home, profile copy, ports ----------------------------------------------------------------------
  await mkdir(home, { mode: 0o700 });
  await copyFile(IDENTITY_SRC, path.join(home, "identity.json"));
  await chmod(path.join(home, "identity.json"), 0o600);
  await cp(PROFILE_SRC, profile, { recursive: true });
  for (const name of await readdir(profile)) {
    if (name.startsWith("Singleton") || name === "DevToolsActivePort") await rm(path.join(profile, name), { force: true });
  }
  // The ports this run uses are picked first: the fixture's and the daemon's (both bypass the proxy below)
  const fixturePort = await freePort();
  let port = await freePort();
  while (port === fixturePort) port = await freePort();
  const manifest = JSON.parse(await readFile(path.join(EXTENSION, "manifest.json"), "utf8"));
  const extId = extensionIdFromKey(manifest.key);
  check("extension ID is the self-built one (allowed by the daemon)", extId === "imlplcjlhgpajopdbpbngiadkcmdbgob", extId);
  // The profile registers the extension under the path it was installed from (here another checkout's build), and Chromium
  // keeps that copy over --load-extension for the same ID. In the copy (never the original), point the registration at the
  // build under test. The check below confirms the served background.js is that build
  const prefsFile = path.join(profile, "Default", "Preferences");
  const prefs = JSON.parse(await readFile(prefsFile, "utf8"));
  const registration = prefs.extensions?.settings?.[extId];
  if (registration) {
    console.log(`note: the profile registered ${extId} at ${registration.path}; the copy now points at ${EXTENSION}`);
    registration.path = EXTENSION;
    await writeFile(prefsFile, JSON.stringify(prefs));
  }
  // Chromium caches the service worker's script (and the extension's compiled scripts) per profile, keyed by the extension's
  // URL: a copy carrying the other checkout's build would run that build's background.js. The copy drops those caches
  // (the pairing lives in Local Extension Settings, which is kept)
  for (const cache of ["Service Worker", "Extension Scripts", "Extension State"]) {
    await rm(path.join(profile, "Default", cache), { recursive: true, force: true });
  }
  const builtBackgroundSha = createHash("sha256").update(await readFile(path.join(EXTENSION, "background.js"))).digest("hex");

  // --- Fixture server and Chromium -----------------------------------------------------------------------------------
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
    // Every connection goes to a closed proxy (127.0.0.1:1) except the fixture and this run's daemon. `<-loopback>` removes
    // Chromium's implicit loopback bypass, so 9009–9012 (the machine-wide daemon's ports) can't be reached by the extension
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
  chromium = spawn(CHROMIUM, chromeArgs, { stdio: ["ignore", logFd, logFd], env, detached: true }); // a group of its own, see cleanUpOnEarlyExit
  cleanup.chromiumPid = chromium.pid;
  const devToolsFile = path.join(profile, "DevToolsActivePort");
  const devPort = await waitFor(
    async () => (await readFile(devToolsFile, "utf8").catch(() => "")).split("\n")[0] || null,
    30_000,
    100,
  );
  if (!devPort) throw new Error("Chromium didn't open its DevTools port");
  const base = `http://127.0.0.1:${devPort.trim()}`;

  // The popup page (an extension page) sets the relay port and checks the block. Its messages are the popup's own
  const popupUrl = `chrome-extension://${extId}/popup.html`;
  const popup = await (await fetch(`${base}/json/new?${encodeURIComponent(popupUrl)}`, { method: "PUT" })).json();
  const page = await cdpConnect(popup.webSocketDebuggerUrl);
  const evaluate = async (expression) =>
    (await page.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result?.value;
  const ready = await waitFor(async () => {
    const value = await evaluate("typeof chrome !== 'undefined' && !!(chrome.runtime && chrome.runtime.sendMessage)").catch(() => false);
    return value === true;
  }, 20_000, 200);
  check("extension popup page loads in headless Chromium", !!ready, popupUrl);
  const servedSha = await evaluate(
    `fetch(chrome.runtime.getURL("background.js")).then((r) => r.arrayBuffer())` +
      `.then((b) => crypto.subtle.digest("SHA-256", b)).then((d) => [...new Uint8Array(d)].map((x) => x.toString(16).padStart(2, "0")).join(""))`,
  );
  check("the loaded extension is the build under test (background.js sha256)", servedSha === builtBackgroundSha, servedSha === builtBackgroundSha ? builtBackgroundSha.slice(0, 16) : `served ${String(servedSha).slice(0, 16)}, built ${builtBackgroundSha.slice(0, 16)}`);

  // The block: the extension's own probes of 9010–9012 must not reach the other daemon. A fetch from the popup goes the
  // same way (the proxy), so "blocked" means the extension can't reach them either
  for (const relay of [9010, 9011, 9012]) {
    const outcome = await evaluate(
      `fetch("http://127.0.0.1:${relay}/browsermcp/status", { mode: "no-cors", signal: AbortSignal.timeout(2000) })` +
        `.then(() => "reachable", (error) => "blocked:" + error.name)`,
    );
    check(`relay port ${relay} is blocked for the extension (proxy)`, String(outcome).startsWith("blocked"), String(outcome));
    if (outcome === "reachable") throw new Error(`port ${relay} answers the extension: stopping (isolation broken)`);
  }
  const relayAnswer = await evaluate(
    `chrome.runtime.sendMessage({ browserControl: "setRelayPort", input: { port: ${port} } }).then((r) => JSON.stringify(r))`,
  );
  check(`extension told to use the run's daemon port ${port}`, typeof relayAnswer === "string" && relayAnswer.includes('"ok":true'), relayAnswer ?? "");
  await fetch(`${base}/json/close/${popup.id}`).catch(() => {});
  page.close();

  // --- Daemon and MCP session ----------------------------------------------------------------------------------------
  const { Client, StdioClientTransport } = await mcpSdk(FORK);
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [path.join(FORK, "packages", "mcp", "dist", "index.js"), "--port", String(port)],
    env: { ...process.env, BROWSER_MCP_HOME: home },
    stderr: "pipe",
  });
  const client = new Client({ name: "input-e2e", version: "0.1.0" });
  cleanup.client = client;
  cleanup.transport = transport;
  await client.connect(transport);
  const run = async (command) => {
    const result = await client.callTool({ name: "browser", arguments: { commands: command } });
    const text = (result.content ?? []).filter((p) => p.type === "text").map((p) => p.text).join("\n");
    return { isError: !!result.isError, text };
  };

  // The first tool call starts the daemon (detached, on this run's port and home)
  await run("tab list").catch(() => {});
  const daemonInfoFile = path.join(home, `daemon-${port}.json`);
  const info = await waitFor(async () => {
    try {
      return JSON.parse(await readFile(daemonInfoFile, "utf8"));
    } catch {
      return null;
    }
  }, 30_000, 100);
  if (!info) throw new Error("the daemon didn't write its daemon-<port>.json");
  cleanup.daemonPid = info.pid;
  check("daemon on the run's port (not 9010–9012)", info.port === port && !RELAY_PORTS_BLOCKED.includes(info.port), `port ${info.port}`);

  // --- View socket (protocol 2) --------------------------------------------------------------------------------------
  const ws = new WebSocket(`ws://127.0.0.1:${port}/view?token=${encodeURIComponent(info.viewToken)}`);
  cleanup.ws = ws;
  const inbox = { hello: [], status: [], nav: [], frames: [], acks: new Map() };
  ws.on("message", (data) => {
    const at = now();
    let msg;
    try {
      msg = JSON.parse(String(data));
    } catch {
      return;
    }
    if (msg?.v !== 1 || typeof msg.type !== "string") return;
    switch (msg.type) {
      case "hello": inbox.hello.push({ at, msg }); break;
      case "status": inbox.status.push({ at, msg }); break;
      case "nav": inbox.nav.push({ at, msg }); break;
      case "frame": {
        // Metadata only: the JPEG bytes aren't kept
        const { jpeg, ...meta } = msg;
        inbox.frames.push({ at, msg: meta });
        break;
      }
      case "ack": inbox.acks.set(msg.id, { at, msg }); break;
      default: break;
    }
  });
  await new Promise((resolve, reject) => {
    ws.once("open", resolve);
    ws.once("error", () => reject(new Error("view socket refused (port or view token)")));
  });

  // --- goto the input fixture (the agent drives). After the view is open, so the page-load frames are seen ------------
  const gotoStart = now();
  let gotoResult = null;
  for (let attempt = 0; attempt < 30 && !gotoResult; attempt++) {
    const r = await run(`goto ${pageUrl("input.html")}`);
    if (!r.isError) gotoResult = r;
    else await sleep(1000);
  }
  check("extension paired and goto of the input fixture works (MCP)", !!gotoResult, gotoResult ? gotoResult.text.split("\n")[0] : "goto failed");
  if (!gotoResult) throw new Error("goto failed: the extension is not connected to this daemon");

  const sendView = (message) => ws.send(JSON.stringify({ v: 1, ...message }));
  let nextId = 1;
  const waitAck = async (id) => waitFor(() => inbox.acks.get(id) ?? null, 5000, 2);
  const waitFrame = (predicate, since, timeoutMs) =>
    waitFor(() => inbox.frames.find((f) => f.at >= since && predicate(f.msg)) ?? null, timeoutMs, 5);
  const waitStatus = (predicate, since, timeoutMs) =>
    waitFor(() => inbox.status.find((s) => s.at >= since && predicate(s.msg)) ?? null, timeoutMs, 5);

  // A static page sends no screencast frame until it paints: if the navigation's paint didn't come, an agent's reload paints it
  let firstInputFrame = await waitFrame((m) => m.url.includes("input.html") && m.cssWidth, gotoStart, 3_000);
  stats.firstFrameInput = firstInputFrame ? firstInputFrame.at - gotoStart : NaN;
  let repainted = false;
  if (!firstInputFrame) {
    repainted = true;
    const reloadStart = now();
    await run("reload");
    firstInputFrame = await waitFrame((m) => m.url.includes("input.html") && m.cssWidth, reloadStart, 10_000);
    stats.firstFrameInput = firstInputFrame ? firstInputFrame.at - reloadStart : NaN;
  }
  const navFrames = inbox.frames.filter((f) => f.at >= gotoStart);
  check("first view frame of the input page with CSS size", !!firstInputFrame, firstInputFrame ? `${firstInputFrame.msg.cssWidth}x${firstInputFrame.msg.cssHeight} CSS px${repainted ? " (after a reload: the navigation's paint sent no frame)" : ""}` : `no frame; ${navFrames.length} frames after goto`);
  const hello = await waitFor(() => inbox.hello[0] ?? null, 5000, 20);
  check("view hello on connect: protocol 2", hello?.msg.protocol === 2, hello ? `protocol ${hello.msg.protocol}, driving ${hello.msg.driving}` : "no hello");
  const drivingStatus = await waitStatus((m) => m.driving === true && m.tabId !== null, gotoStart, 5000);
  check("status: driving on the agent's tab after goto", !!drivingStatus, drivingStatus ? `tab ${drivingStatus.msg.tabId}` : "no status driving");
  const cssW = firstInputFrame?.msg.cssWidth ?? 0;
  const cssH = firstInputFrame?.msg.cssHeight ?? 0;
  check("button and field centres lie in the frame's CSS size", BUTTON.x < cssW && FIELD.y < cssH, `${cssW}x${cssH}; button ${BUTTON.x},${BUTTON.y}; field ${FIELD.x},${FIELD.y}`);

  // Clicks through the view (protocol 2): the first input takes over from the driving agent
  async function clickAt(x, y, expectTitle, label) {
    sendView({ type: "mouse", action: "move", x, y, button: "none", clickCount: 0, modifiers: 0 });
    const idDown = nextId++;
    const tDown = now();
    sendView({ type: "mouse", action: "down", x, y, button: "left", clickCount: 1, modifiers: 0, id: idDown });
    const downAck = await waitAck(idDown);
    const idUp = nextId++;
    const tUp = now();
    sendView({ type: "mouse", action: "up", x, y, button: "left", clickCount: 1, modifiers: 0, id: idUp });
    const upAck = await waitAck(idUp);
    const effect = upAck && expectTitle ? await waitFrame((m) => m.title === expectTitle, upAck.at, 3000) : null;
    return {
      label,
      ok: !!downAck?.msg.ok && !!upAck?.msg.ok,
      error: downAck?.msg.error ?? upAck?.msg.error,
      downMs: downAck ? downAck.at - tDown : NaN,
      upMs: upAck ? upAck.at - tUp : NaN,
      clickMs: upAck ? upAck.at - tDown : NaN,
      effectMs: effect && upAck ? Math.max(0, effect.at - upAck.at) : NaN,
      effectShown: !!effect,
      effectExpected: !!expectTitle,
    };
  }

  // Click 1 is the takeover: the agent pauses, reason "user"
  const takeoverStart = now();
  const first = await clickAt(BUTTON.x, BUTTON.y, "clicked 1", "click 1");
  const takeover = await waitStatus((m) => m.driving === false && m.reason === "user", takeoverStart, 3000);
  check("takeover: status driving false, reason user after the first view input", !!takeover, takeover ? `tab ${takeover.msg.tabId}` : "no status with reason user");

  const clickRuns = [first];
  for (let n = 2; n <= CLICKS; n++) clickRuns.push(await clickAt(BUTTON.x, BUTTON.y, `clicked ${n}`, `click ${n}`));
  const clicksOk = clickRuns.filter((c) => c.ok).length;
  check(`${CLICKS}/${CLICKS} clicks acked ok`, clicksOk === CLICKS, clickRuns.find((c) => !c.ok)?.error ?? "");
  const effectsOk = clickRuns.filter((c) => c.effectShown).length;
  check(`${CLICKS}/${CLICKS} click effects in view frames (title "clicked N")`, effectsOk === CLICKS, `${effectsOk}/${CLICKS}`);
  stats.clickMs = clickRuns.map((c) => c.clickMs);
  stats.downMs = clickRuns.map((c) => c.downMs);
  stats.upMs = clickRuns.map((c) => c.upMs);
  stats.effectMs = clickRuns.map((c) => c.effectMs);

  // Resume (the view's Resume hands the tab back), then read the result through MCP
  const resumeStart = now();
  sendView({ type: "resume" });
  const resumed = await waitStatus((m) => m.driving === true, resumeStart, 5000);
  check("resume: status driving true again", !!resumed);
  const resultAfterClicks = await run("get text #result");
  check(`result after ${CLICKS} clicks (MCP get text #result)`, resultAfterClicks.text.includes(`clicked ${CLICKS}`), resultAfterClicks.text.split("\n")[0]);

  // Typing: a second takeover, then click the field, type, Backspace, Enter
  const typingStart = now();
  const focus = await clickAt(FIELD.x, FIELD.y, null, "focus field");
  check("field click acked ok", focus.ok, focus.error ?? "");
  const retake = await waitStatus((m) => m.driving === false && m.reason === "user", typingStart, 3000);
  check("takeover again: reason user after the next view input", !!retake);
  const sendAck = async (message) => {
    const id = nextId++;
    sendView({ ...message, id });
    return waitAck(id);
  };
  const typed = await sendAck({ type: "text", text: "hello" });
  check("text input acked ok", !!typed?.msg.ok, typed?.msg.error ?? "");
  const backspace = await sendAck({ type: "key", action: "press", key: "Backspace", modifiers: 0 });
  check("Backspace acked ok", !!backspace?.msg.ok, backspace?.msg.error ?? "");
  const enterAt = now();
  const enter = await sendAck({ type: "key", action: "press", key: "Enter", modifiers: 0 });
  check("Enter acked ok", !!enter?.msg.ok, enter?.msg.error ?? "");
  stats.enterAckMs = enter ? enter.at - enterAt : NaN;
  const submitted = enter ? await waitFrame((m) => m.title === "submitted hell", enter.at, 3000) : null;
  stats.enterEffectMs = submitted && enter ? Math.max(0, submitted.at - enter.at) : NaN;
  check("Enter shows the result in a view frame (title \"submitted hell\")", !!submitted, submitted ? `${stats.enterEffectMs.toFixed(1)} ms after ack` : "no frame");

  // Read the field and the result through MCP after the user hands back
  const resume2Start = now();
  sendView({ type: "resume" });
  await waitStatus((m) => m.driving === true, resume2Start, 5000);
  const value = await run("get value #name");
  check("field value is \"hell\" (MCP get value #name)", value.text.trim().split("\n").some((l) => l.trim() === "hell"), value.text.split("\n")[0]);
  const result = await run("get text #result");
  check("result line is \"submitted hell\" (MCP get text #result)", result.text.includes("submitted hell"), result.text.split("\n")[0]);
  const title = await run("get title");
  check("page title is \"submitted hell\" (MCP get title)", title.text.includes("submitted hell"), title.text.split("\n")[0]);

  // Frame rate on the animated fixture
  const navStart = now();
  const animated = await run(`goto ${pageUrl("animated.html")}`);
  stats.gotoAnimatedMs = now() - navStart;
  check("goto animated fixture", !animated.isError, `${animated.text.split("\n")[0]} (${stats.gotoAnimatedMs.toFixed(0)} ms)`);
  const firstAnimated = await waitFrame((m) => m.url.includes("animated.html"), navStart, 15_000);
  stats.firstFrameAnimated = firstAnimated ? firstAnimated.at - navStart : NaN;
  check("first view frame after goto (animated page)", !!firstAnimated, firstAnimated ? `${stats.firstFrameAnimated.toFixed(1)} ms after the goto was sent` : "no frame");
  const windowStart = now();
  let driving = true;
  const keep = (async () => {
    while (driving) {
      await run("get title").catch(() => {});
      await sleep(1000);
    }
  })();
  await sleep(FPS_SECONDS * 1000);
  driving = false;
  await keep;
  const windowEnd = now();
  const windowFrames = inbox.frames.filter((f) => f.at >= windowStart && f.at <= windowEnd && f.msg.url.includes("animated.html"));
  let maxGap = 0;
  for (let i = 1; i < windowFrames.length; i++) maxGap = Math.max(maxGap, windowFrames[i].at - windowFrames[i - 1].at);
  const seconds = (windowEnd - windowStart) / 1000;
  stats.fps = windowFrames.length / seconds;
  stats.maxGap = maxGap;
  const buckets = new Map();
  for (const f of windowFrames) {
    const s = Math.floor((f.at - windowStart) / 1000);
    buckets.set(s, (buckets.get(s) ?? 0) + 1);
  }
  stats.buckets = [...buckets.entries()].sort((a, b) => a[0] - b[0]);
  const fullSeconds = Math.floor(seconds);
  const everySecond = Array.from({ length: fullSeconds }, (_, s) => buckets.get(s) ?? 0).every((n) => n > 0);
  check("frames arrive during every second of the animation", everySecond, stats.buckets.map(([s, n]) => `${s}s:${n}`).join(" "));
} catch (error) {
  check("run completed", false, error instanceof Error ? error.message : String(error));
} finally {
  // --- Cleanup: only what this run started -----------------------------------------------------------------------------
  try {
    cleanup.ws?.close();
  } catch {}
  await cleanup.client?.close().catch(() => {});
  if (cleanup.daemonPid && (await environHas(cleanup.daemonPid, `BROWSER_MCP_HOME=${cleanup.tmp}/home`))) {
    process.kill(cleanup.daemonPid, "SIGTERM");
  }
  const daemonGone = cleanup.daemonPid ? await waitGone(cleanup.daemonPid, 10_000) : true;
  if (cleanup.chromiumPid && (await cmdlineHas(cleanup.chromiumPid, cleanup.tmp))) {
    process.kill(cleanup.chromiumPid, "SIGTERM");
  }
  const chromiumGone = cleanup.chromiumPid ? await waitGone(cleanup.chromiumPid, 15_000) : true;
  await cleanup.fixtures?.close?.();
  // Leftovers of this run (any process whose command line names our temp dir)
  const findLeftovers = async () => {
    const found = [];
    for (const name of await readdir("/proc").catch(() => [])) {
      if (!/^\d+$/.test(name) || Number(name) === process.pid) continue;
      if (await cmdlineHas(Number(name), cleanup.tmp)) found.push(Number(name));
    }
    return found;
  };
  // Chromium's children exit a moment after the browser does: wait for them, then name any that stay
  const leftovers = (await waitFor(async () => ((await findLeftovers()).length === 0 ? [] : null), 10_000, 200)) ?? (await findLeftovers());
  if (leftovers.length) {
    for (const pid of leftovers) {
      const cmd = (await readFile(`/proc/${pid}/cmdline`, "utf8").catch(() => "")).split("\0")[0];
      console.log(`leftover pid ${pid}: ${cmd}`);
    }
  }
  await rm(cleanup.tmp, { recursive: true, force: true });
  const otherAliveAfter = otherPid ? processAlive(otherPid) : null;
  check("this run's daemon and Chromium are gone", daemonGone && chromiumGone && leftovers.length === 0, `daemon ${daemonGone ? "gone" : "alive"}, chromium ${chromiumGone ? "gone" : "alive"}, leftovers ${leftovers.length}`);
  check("the machine-wide daemon was not touched", otherPid === null || otherAliveBefore === otherAliveAfter, otherPid ? `pid ${otherPid} ${otherAliveAfter ? "alive" : "gone"}` : "not found before the run");
  exitCode = results.every((r) => r.ok) ? 0 : 1;
}

if (stats.clickMs) {
  const line = (label, xs) => `${label} median ${fmt(median(xs))} ms, max ${fmt(Math.max(...xs))} ms`;
  console.log(`NUMBERS clicks n=${stats.clickMs.length}:`);
  console.log(`  click send(down)->ack(up): ${line("", stats.clickMs).trim()}`);
  console.log(`  send->ack per message: down ${line("", stats.downMs).trim()}; up ${line("", stats.upMs).trim()}`);
  console.log(`  ack(up)->effect frame: ${line("", stats.effectMs).trim()}`);
  console.log(`  Enter: send->ack ${fmt(stats.enterAckMs)} ms, ack->effect frame ${fmt(stats.enterEffectMs)} ms`);
  console.log(`  first frame after goto: input page ${fmt(stats.firstFrameInput)} ms, animated page ${fmt(stats.firstFrameAnimated)} ms (goto call ${fmt(stats.gotoAnimatedMs)} ms)`);
  const warm = stats.clickMs.slice(1);
  if (warm.length) console.log(`  clicks 2..n (without the first, which attaches the tab): click median ${fmt(median(warm))} ms, max ${fmt(Math.max(...warm))} ms`);
  console.log(`  animation ${FPS_SECONDS} s: fps ${fmt(stats.fps)}, max gap ${fmt(stats.maxGap)} ms, per second ${(stats.buckets ?? []).map(([s, n]) => `${s}s:${n}`).join(" ")}`);
}
const failed = results.filter((r) => !r.ok).length;
console.log(failed === 0 ? `E2E OK (${results.length} checks)` : `E2E FAILED (${failed} of ${results.length})`);
process.exit(exitCode);
