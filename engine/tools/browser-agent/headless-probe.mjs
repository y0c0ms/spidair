// Headless probe: does the BrowserMCP extension answer the view socket while a page animates?
// Usage: node headless-probe.mjs [--fork <browsermcp-fork dir>] [--seconds <n>] [--daemon-json <path>]
// Reads the daemon's daemon.json (mode must be 0600), opens the viewer on WS /view with its viewToken, drives
// fixture/animated.html through one MCP session (a `get title` every second keeps the status "driving"), and counts
// frame messages per second and the max gap between frames. Prints hello/status/caption counts and the tab list.
// Starts no Chromium and no daemon: it expects the daemon and the extension to be running already.
// Exits 1 if hello is missing or no frames arrive.
import { stat } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";

import { openBrowserSession, readDaemonInfo, serveFixtures, sleep, waitFor } from "./lib.mjs";

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const fork = path.resolve(flag("--fork", path.join(homedir(), "src", "dev", "browsermcp-view")));
const seconds = Number(flag("--seconds", "10"));
const daemonJson = flag("--daemon-json", path.join(homedir(), ".browsermcp", "daemon.json"));

let failures = 0;
function check(name, ok, detail = "") {
  if (!ok) failures++;
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
function parseMessage(text) {
  try {
    const msg = JSON.parse(text);
    return msg && msg.v === 1 && typeof msg.type === "string" ? msg : null;
  } catch {
    return null;
  }
}

const mode = (await stat(daemonJson)).mode & 0o777;
check("daemon.json mode is 0600", mode === 0o600, `mode ${mode.toString(8)}`);

const counts = { hello: 0, status: 0, caption: 0, frame: 0 };
const frameTimes = [];
let ws;
let driver;
const fixtures = await serveFixtures();
try {
  const info = await readDaemonInfo(daemonJson);
  if (!info) throw new Error(`no readable daemon info at ${daemonJson}`);
  ws = new WebSocket(`ws://127.0.0.1:${info.port}/view?token=${encodeURIComponent(info.viewToken)}`);
  let firstHello = null;
  ws.addEventListener("message", (event) => {
    const msg = parseMessage(String(event.data));
    if (!msg) return;
    if (msg.type in counts) counts[msg.type]++;
    if (msg.type === "hello" && !firstHello) firstHello = msg;
    if (msg.type === "frame") frameTimes.push(Date.now());
  });
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", () => reject(new Error("view socket refused (wrong port or token)")), { once: true });
  });
  const hello = await waitFor(() => firstHello, 5000, 50);
  check("view connects and gets hello (protocol 1)", !!hello, hello ? `protocol ${hello.protocol}` : "no hello");

  driver = await openBrowserSession(fork, "headless-probe", daemonJson);
  const nav = await driver.run(`goto ${fixtures.url("animated.html")}`);
  check("goto animated fixture", !nav.isError, nav.text.split("\n")[0]);

  const tabs = await driver.run("tab list");
  console.log(`tab list:\n${tabs.text}`);

  const start = Date.now();
  let driving = true;
  const keep = (async () => {
    while (driving) {
      await driver.run("get title").catch(() => {});
      await sleep(1000);
    }
  })();
  await sleep(seconds * 1000);
  driving = false;
  await keep;

  const window = (Date.now() - start) / 1000;
  let maxGap = 0;
  for (let i = 1; i < frameTimes.length; i++) maxGap = Math.max(maxGap, frameTimes[i] - frameTimes[i - 1]);
  const fps = frameTimes.length / window;
  const perSecond = new Map();
  for (const t of frameTimes) {
    const bucket = Math.floor((t - start) / 1000);
    perSecond.set(bucket, (perSecond.get(bucket) ?? 0) + 1);
  }
  console.log(`frames per second (bucket: count): ${[...perSecond.entries()].sort((a, b) => a[0] - b[0]).map(([s, n]) => `${s}s:${n}`).join(" ")}`);
  console.log(`window ${window.toFixed(1)} s, frames ${frameTimes.length}, fps ${fps.toFixed(1)}, max gap ${maxGap} ms`);
  check("frames arrive while the page animates", frameTimes.length > 0, `${frameTimes.length} frames`);
} catch (error) {
  failures++;
  console.log(`FAIL exception — ${error instanceof Error ? error.message : String(error)}`);
} finally {
  console.log(`messages: ${JSON.stringify(counts)}`);
  ws?.close();
  await driver?.close();
  fixtures.close();
}
console.log(failures === 0 ? "PROBE OK" : `PROBE FAILED (${failures})`);
process.exit(failures === 0 ? 0 : 1);
