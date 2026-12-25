// STOP KEY check: a live view's Stop pauses a driving agent, and Resume lets it go on.
// Usage: node view-stop.mjs [--fork <browsermcp-fork dir>] [--daemon-json <path>]
// A driver (one MCP session, `get title` every 1.5 s) runs in parallel. The viewer (WS /view, its own token) waits for
// status driving:true, sends stop and times the status driving:false. Then it checks the driver's next command fails
// with the PAUSED message, sends resume and checks the next command succeeds. Prints PASS/FAIL per check, exits 1 on a FAIL.
import { homedir } from "node:os";
import path from "node:path";

import { openBrowserSession, readDaemonInfo, serveFixtures, sleep, waitFor } from "./lib.mjs";

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const fork = path.resolve(flag("--fork", path.join(homedir(), "src", "dev", "browsermcp-view")));
const daemonJson = flag("--daemon-json", undefined);
const STOP_LIMIT_MS = 2000;

let failures = 0;
function check(name, ok, detail = "") {
  if (!ok) failures++;
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}

// Every view message arrives here; `waitMsg` resolves with the first one that matches after `since`
const inbox = [];
function waitMsg(match, timeoutMs, since = 0) {
  return waitFor(() => inbox.find((m) => m.at >= since && match(m.msg)), timeoutMs, 20);
}

const fixtures = await serveFixtures();
const driver = await openBrowserSession(fork, "spidair-view-stop", daemonJson);
const driverLog = [];
let driving = true;
const driverLoop = (async () => {
  await driver.run(`goto ${fixtures.url("index.html")}`);
  while (driving) {
    const r = await driver.run("get title");
    driverLog.push({ at: Date.now(), ok: !r.isError, text: r.text });
    await sleep(1500);
  }
})();

let ws;
try {
  const info = await waitFor(() => readDaemonInfo(daemonJson), 30_000, 200);
  if (!info) throw new Error("daemon.json did not appear (the driver did not start a daemon)");
  ws = new WebSocket(`ws://127.0.0.1:${info.port}/view?token=${encodeURIComponent(info.viewToken)}`);
  ws.addEventListener("message", (event) => {
    const msg = parseMessage(String(event.data));
    if (msg) inbox.push({ at: Date.now(), msg });
  });
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve, { once: true });
    ws.addEventListener("error", () => reject(new Error("view socket refused (wrong port or token)")), { once: true });
  });

  const hello = await waitMsg((m) => m.type === "hello", 5000);
  check("view connects and gets hello (protocol 1)", !!hello, hello ? `protocol ${hello.msg.protocol}` : "no hello");

  const driveOn = await waitMsg((m) => m.type === "status" && m.driving === true, 30_000);
  check("status driving:true while the driver runs", !!driveOn);

  // Stop, mid-run: the driver keeps issuing commands every 1.5 s
  const stopAt = Date.now();
  ws.send(JSON.stringify({ v: 1, type: "stop" }));
  const driveOff = await waitMsg((m) => m.type === "status" && m.driving === false, STOP_LIMIT_MS + 3000, stopAt);
  const latency = driveOff ? driveOff.at - stopAt : Infinity;
  check(`stop: status driving:false within ${STOP_LIMIT_MS} ms`, latency <= STOP_LIMIT_MS, `${latency} ms`);

  const paused = await waitFor(
    () => driverLog.find((e) => e.at >= stopAt && !e.ok && /paused/i.test(e.text)),
    6000,
    50,
  );
  check("driver's next command fails with the PAUSED message", !!paused, paused ? paused.text.split("\n")[0] : "no PAUSED reply");
  const successWhilePaused = driverLog.filter((e) => e.at >= stopAt + 200 && e.ok);
  check("no command succeeds while paused", successWhilePaused.length === 0, `${successWhilePaused.length} succeeded`);

  // Resume: the next command goes through
  const resumeAt = Date.now();
  ws.send(JSON.stringify({ v: 1, type: "resume" }));
  const driveBack = await waitMsg((m) => m.type === "status" && m.driving === true, 5000, resumeAt);
  check("resume: status driving:true again", !!driveBack, driveBack ? `${driveBack.at - resumeAt} ms` : "no status");
  const ok = await waitFor(() => driverLog.find((e) => e.at >= resumeAt && e.ok), 8000, 50);
  check("driver's next command succeeds after resume", !!ok);
} catch (error) {
  failures++;
  console.log(`FAIL exception — ${error instanceof Error ? error.message : String(error)}`);
} finally {
  driving = false;
  await driverLoop.catch(() => {});
  ws?.close();
  await driver.close();
  fixtures.close();
}
console.log(failures === 0 ? "VIEW-STOP OK" : `VIEW-STOP FAILED (${failures})`);
process.exit(failures === 0 ? 0 : 1);

function parseMessage(text) {
  try {
    const msg = JSON.parse(text);
    return msg && msg.v === 1 && typeof msg.type === "string" ? msg : null;
  } catch {
    return null;
  }
}
