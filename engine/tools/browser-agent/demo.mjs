// Visible tour for the live view: one MCP session for N seconds (default 60), 1.5 s between actions.
// Usage: node demo.mjs [--seconds 60] [--fork <browsermcp-view dir>] [--log <timeline.jsonl>]
// Tour: index page (click Name, type, click Go, read the result), animated page (12 s), static page (12 s),
// screenshot, then `get title` every 1.5 s until N seconds have passed. Writes one JSON line per action to --log
// (time in ms from the start, the action's label, ok or not) and the two segments: "animated" and "static".
// Run it next to the viewer (`view_dump`): the viewer's stdout has the caption per second, this log has the actions.
import { createWriteStream } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";

import { openBrowserSession, serveFixtures, sleep } from "./lib.mjs";

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const seconds = Number(flag("--seconds", "60"));
const fork = path.resolve(flag("--fork", path.join(homedir(), "src", "dev", "browsermcp-view")));
const logPath = flag("--log", null);
const PAUSE_MS = 1500;
const SEGMENT_MS = 12_000;

const fixtures = await serveFixtures();
const session = await openBrowserSession(fork, "spidair-browser-agent-demo");
const log = logPath ? createWriteStream(logPath) : null;
const t0 = Date.now();
const elapsed = () => Date.now() - t0;
const segments = [];
let failures = 0;

async function action(label, command, pauseMs = PAUSE_MS) {
  const at = elapsed();
  const result = await session.run(command);
  const entry = { t_ms: at, label, ok: !result.isError, took_ms: elapsed() - at };
  if (result.isError) failures++;
  log?.write(`${JSON.stringify(entry)}\n`);
  console.log(`${String(at).padStart(6)} ms ${entry.ok ? "ok  " : "FAIL"} ${label}${entry.ok ? "" : ` — ${result.text.split("\n")[0]}`}`);
  await sleep(pauseMs);
  return entry;
}

async function segment(name, page, holdMs) {
  const start = elapsed();
  await action(`navigate to ${name} page`, `goto ${fixtures.url(page)}`, 0);
  // The segment counts from when the page has loaded, to the next navigation
  const loaded = elapsed();
  await sleep(holdMs);
  segments.push({ name, start_ms: loaded, end_ms: elapsed(), navigate_started_ms: start });
}

try {
  await action("navigate to the index fixture", `goto ${fixtures.url("index.html")}`);
  await action("click the Name field", 'click getByLabel("Name")');
  await action("type a text (caption hides it)", 'type "demo text"');
  await action("click Go", 'click getByRole("button", { name: "Go" })');
  await action("read the result", "get text #out");
  await segment("animated", "animated.html", SEGMENT_MS);
  await segment("static", "static.html", SEGMENT_MS);
  await action("screenshot", "screenshot");
  while (elapsed() < seconds * 1000) {
    await action("read the title (idle)", "get title");
  }
} catch (error) {
  failures++;
  console.log(`FAIL exception — ${error instanceof Error ? error.message : String(error)}`);
} finally {
  const end = elapsed();
  log?.write(`${JSON.stringify({ segments, total_ms: end })}\n`);
  log?.end();
  await session.close();
  fixtures.close();
  console.log(`segments ${JSON.stringify(segments)}`);
  console.log(`done in ${end} ms, ${failures} failed action(s)`);
}
process.exit(failures === 0 ? 0 : 1);
