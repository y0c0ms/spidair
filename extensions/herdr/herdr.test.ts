// Tests for the herdr integration. The herdr binary is a Node stub that appends its argv as one JSON line.
// Run: node --test --experimental-strip-types extensions/herdr/herdr.test.ts
// Real child processes and their exit timing are the thing under test, so these tests wait on the
// log file (polling) instead of fake timers. Each step waits for its own report before the next event.
import { test } from "node:test";
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtempSync, readFileSync, readdirSync, writeFileSync, chmodSync, existsSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { createHerdrExtension, formatAgents, parseAgents, percentOf } from "./index.ts";
import { clean, herdrEnv, Lane, makeSeq, metadataArgs, paneDirFor, paneFileName, resumeArgv, stateArgs } from "./reporter.ts";

// No require/import statement: a stub under a tmpdir inside a "type": "module" package (TMPDIR=<repo>/.cache/tmp)
// runs as ESM, elsewhere as CommonJS. process.getBuiltinModule works in both.
const STUB = `#!/usr/bin/env node
const fs = process.getBuiltinModule("node:fs");
const ms = Number(process.env.STUB_SLEEP_MS || 0);
const go = () => fs.appendFileSync(process.env.STUB_LOG, JSON.stringify(process.argv.slice(2)) + "\\n");
if (ms > 0) setTimeout(go, ms); else go();
`;

type Argv = string[];
type Handler = (event: unknown, ctx: unknown) => unknown;
type ExecFn = (cmd: string, args: string[], opts: unknown) => Promise<{ stdout: string; stderr: string; code: number }>;

interface Setup {
  bin: string;
  log: string;
  cleanup: () => void;
}

function setup(): Setup {
  const dir = mkdtempSync(join(tmpdir(), "spidair-herdr-"));
  const bin = join(dir, "herdr");
  const log = join(dir, "calls.log");
  writeFileSync(bin, STUB);
  chmodSync(bin, 0o755);
  process.env.STUB_LOG = log;
  return { bin, log, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

function herdrVars(bin: string): NodeJS.ProcessEnv {
  return { HERDR_ENV: "1", HERDR_PANE_ID: "w1:p1", HERDR_BIN_PATH: bin };
}

function readLog(log: string): Argv[] {
  if (!existsSync(log)) return [];
  return readFileSync(log, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l) as Argv);
}

// Polls the log until pred holds. Throws with the lines seen when it times out.
async function waitFor(log: string, pred: (lines: Argv[]) => boolean, ms = 4000): Promise<Argv[]> {
  const end = Date.now() + ms;
  for (;;) {
    const lines = readLog(log);
    if (pred(lines)) return lines;
    if (Date.now() > end) throw new Error(`timed out, log: ${JSON.stringify(lines)}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

const states = (lines: Argv[]) => lines.filter((a) => a[1] === "report-agent");
const metas = (lines: Argv[]) => lines.filter((a) => a[1] === "report-metadata");
const stateOf = (a: Argv) => a[a.indexOf("--state") + 1];
const valueOf = (a: Argv, flag: string) => a[a.indexOf(flag) + 1];

function fakePi(opts: { sessionName?: string; exec?: ExecFn } = {}) {
  const handlers = new Map<string, Handler[]>();
  const commands = new Map<string, { handler: (args: string, ctx: unknown) => Promise<void> }>();
  const events = new EventEmitter();
  const execCalls: unknown[][] = [];
  const exec: ExecFn = async (cmd, args, o) => {
    execCalls.push([cmd, args, o]);
    return opts.exec ? opts.exec(cmd, args, o) : { stdout: "", stderr: "", code: 0 };
  };
  const pi = {
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    registerCommand(name: string, o: { handler: (args: string, ctx: unknown) => Promise<void> }) {
      commands.set(name, o);
    },
    getSessionName: () => opts.sessionName,
    exec,
    events,
  };
  const fire = async (name: string, event: unknown = {}, ctx: unknown = ctxFor()) => {
    for (const fn of handlers.get(name) ?? []) await fn(event, ctx);
  };
  return { pi: pi as unknown as ExtensionAPI, handlers, commands, execCalls, fire, events };
}

function ctxFor(id = "sess-abc", model: { provider: string; id: string } | undefined = { provider: "anthropic", id: "claude-opus" }, file?: string) {
  return { sessionManager: { getSessionId: () => id, getSessionFile: () => file }, model, ui: { notify: () => undefined } };
}

test("pane file: written on session start, replaced on a switch, kept on other shutdowns, removed on quit", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  const paneDir = mkdtempSync(join(tmpdir(), "spidair-panes-"));
  const path = join(paneDir, "w1_p1.json");
  const read = () => JSON.parse(readFileSync(path, "utf8"));
  try {
    const f = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0, paneDir, pid: 4242 })(f.pi);
    await f.fire("session_start", {}, ctxFor("sess-1", undefined, "/s/2026_sess-1.jsonl"));
    assert.deepEqual(read(), { pane: "w1:p1", pid: 4242, sessionId: "sess-1", sessionFile: "/s/2026_sess-1.jsonl" });
    // /resume: the old session shuts down (not a quit), the new one starts and replaces the record.
    await f.fire("session_shutdown", { reason: "resume" });
    assert.ok(existsSync(path));
    const g = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0, paneDir, pid: 4242 })(g.pi);
    await g.fire("session_start", {}, ctxFor("sess-2", undefined, "/s/2026_sess-2.jsonl"));
    assert.equal(read().sessionId, "sess-2");
    assert.equal(read().sessionFile, "/s/2026_sess-2.jsonl");
    await g.fire("session_shutdown", { reason: "quit" });
    assert.equal(existsSync(path), false);
    // No temp files left behind.
    assert.deepEqual(readdirSync(paneDir), []);
  } finally {
    s.cleanup();
    rmSync(paneDir, { recursive: true, force: true });
  }
});

test("pane dir and file name helpers", () => {
  assert.equal(paneDirFor({ XDG_STATE_HOME: "/x", HOME: "/h" }), "/x/spidair/herdr-panes");
  assert.equal(paneDirFor({ HOME: "/h" }), "/h/.local/state/spidair/herdr-panes");
  assert.equal(paneDirFor({}), undefined);
  assert.equal(paneFileName("w5:p1M"), "w5_p1M.json");
  assert.equal(paneFileName("../x"), ".._x.json");
});

test("no-op outside herdr: no handlers, no commands, no spawn", async () => {
  const s = setup();
  try {
    const cases: NodeJS.ProcessEnv[] = [
      {},
      { HERDR_ENV: "1", HERDR_PANE_ID: "w1:p1" },
      { HERDR_ENV: "1", HERDR_BIN_PATH: s.bin },
      { HERDR_PANE_ID: "w1:p1", HERDR_BIN_PATH: s.bin },
      { HERDR_ENV: "0", HERDR_PANE_ID: "w1:p1", HERDR_BIN_PATH: s.bin },
    ];
    for (const env of cases) {
      const f = fakePi();
      createHerdrExtension({ env })(f.pi);
      assert.equal(f.handlers.size, 0);
      assert.equal(f.commands.size, 0);
      await f.fire("session_start");
    }
    assert.equal(readLog(s.log).length, 0);
    assert.equal(herdrEnv({ HERDR_ENV: "1", HERDR_PANE_ID: "p", HERDR_BIN_PATH: "/x" })?.pane, "p");
  } finally {
    s.cleanup();
  }
});

test("exact argv for state reports with resume command and increasing seq", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const f = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0 })(f.pi);
    await f.fire("session_start");
    await waitFor(s.log, (l) => states(l).length >= 1);
    await f.fire("agent_start");
    await waitFor(s.log, (l) => states(l).length >= 2);
    await f.fire("agent_settled");
    const all = await waitFor(s.log, (l) => states(l).length >= 3);
    const st = states(all);
    assert.deepEqual(st.map(stateOf), ["idle", "working", "idle"]);
    assert.deepEqual(st[0].slice(0, 9), ["pane", "report-agent", "w1:p1", "--source", "spidair", "--agent", "spidair", "--state", "idle"]);
    assert.equal(st[0][9], "--seq");
    assert.deepEqual(st[0].slice(11), ["--", "spidair", "--session", "sess-abc", "--model", "anthropic/claude-opus"]);
    const seqs = st.map((a) => Number(a[10]));
    assert.match(String(seqs[0]), /^\d{13}$/);
    assert.ok(seqs[1] > seqs[0] && seqs[2] > seqs[1], `seq not increasing: ${seqs}`);
  } finally {
    s.cleanup();
  }
});

test("ui prompts report blocked with a message, then return to the run state", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const f = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0 })(f.pi);
    await f.fire("session_start");
    await waitFor(s.log, (l) => states(l).length >= 1);
    await f.fire("agent_start");
    await waitFor(s.log, (l) => states(l).length >= 2);
    await f.fire("ui_prompt_start", { kind: "confirm", title: "Allow  rm -rf?\n now" });
    const a = await waitFor(s.log, (l) => states(l).length >= 3);
    const blocked = states(a)[2];
    assert.equal(stateOf(blocked), "blocked");
    assert.equal(valueOf(blocked, "--message"), "waiting: Allow rm -rf? now");
    await f.fire("ui_prompt_end", {});
    const b = await waitFor(s.log, (l) => states(l).length >= 4);
    assert.equal(stateOf(states(b)[3]), "working");
    assert.equal(states(b)[3].includes("--message"), false);
  } finally {
    s.cleanup();
  }
});

test("drop-stale: while one report is in flight only the latest queued one is sent", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    process.env.STUB_SLEEP_MS = "200";
    const lane = new Lane(s.bin, 2000);
    lane.send(["a"]);
    lane.send(["b"]);
    lane.send(["c"]);
    await lane.drain(3000);
    delete process.env.STUB_SLEEP_MS;
    assert.deepEqual(readLog(s.log), [["a"], ["c"]]);
  } finally {
    delete process.env.STUB_SLEEP_MS;
    s.cleanup();
  }
});

test("a slow stub never blocks the extension and is killed at the timeout", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    process.env.STUB_SLEEP_MS = "5000";
    const f = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), timeoutMs: 300 })(f.pi);
    const t0 = Date.now();
    await f.fire("session_start");
    await f.fire("agent_start");
    await f.fire("agent_settled");
    await f.fire("ui_prompt_start", { title: "x" });
    const took = Date.now() - t0;
    assert.ok(took < 200, `handlers blocked for ${took} ms`);
    // Kill timeout is 300 ms. The stub would only write after 5 s, so the log must stay empty.
    await new Promise((r) => setTimeout(r, 500));
    delete process.env.STUB_SLEEP_MS;
    assert.equal(readLog(s.log).length, 0);
  } finally {
    delete process.env.STUB_SLEEP_MS;
    s.cleanup();
  }
});

test("a binary that cannot be spawned does not throw", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const f = fakePi();
    createHerdrExtension({ env: herdrVars("/nonexistent/herdr-bin") })(f.pi);
    await f.fire("session_start");
    await f.fire("agent_start");
    await f.fire("agent_settled");
    assert.equal(readLog(s.log).length, 0);
  } finally {
    s.cleanup();
  }
});

test("release on quit only, with the release command; other reasons do not release", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const first = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0 })(first.pi);
    await first.fire("session_start");
    await first.fire("session_shutdown", { reason: "new" });
    await waitFor(s.log, (l) => states(l).length >= 1);
    assert.equal(readLog(s.log).filter((a) => a[1] === "release-agent").length, 0);

    const second = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0 })(second.pi);
    await second.fire("session_start");
    await second.fire("session_shutdown", { reason: "quit" });
    const lines = await waitFor(s.log, (l) => l.some((a) => a[1] === "release-agent"));
    const rel = lines.find((a) => a[1] === "release-agent");
    assert.ok(rel);
    assert.deepEqual(rel.slice(0, 8), ["pane", "release-agent", "w1:p1", "--source", "spidair", "--agent", "spidair", "--seq"]);
  } finally {
    s.cleanup();
  }
});

test("metadata: title, display name, tokens, ttl; bus updates are throttled", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const f = fakePi({ sessionName: "My session" });
    const clock = 10_000;
    createHerdrExtension({ env: herdrVars(s.bin), now: () => clock, metadataIntervalMs: 300 })(f.pi);
    await f.fire("session_start");
    const first = await waitFor(s.log, (l) => metas(l).length >= 1 && states(l).length >= 1);
    const m0 = metas(first)[0];
    assert.deepEqual(m0.slice(0, 8), ["pane", "report-metadata", "w1:p1", "--source", "user:spidair", "--agent", "spidair", "--title"]);
    assert.equal(valueOf(m0, "--title"), "My session");
    assert.equal(valueOf(m0, "--display-agent"), "spidair: anthropic/claude-opus");
    assert.equal(valueOf(m0, "--ttl-ms"), "600000");
    assert.equal(m0.includes("--token"), false);

    // Three bus updates in one window: nothing sent right away, one trailing report after the window.
    f.events.emit("spidair:ctx", { pct: 42.4 });
    f.events.emit("spidair:cache-stats", 97);
    f.events.emit("spidair:ctx", 43);
    await new Promise((r) => setTimeout(r, 50));
    assert.equal(metas(readLog(s.log)).length, 1, "metadata must be throttled inside the window");
    const all = await waitFor(s.log, (l) => metas(l).length >= 2, 2000);
    const m1 = metas(all)[1];
    assert.ok(m1.includes("ctx=43%"));
    assert.ok(m1.includes("cache=97%"));
    assert.ok(Number(valueOf(m1, "--seq")) > Number(valueOf(m0, "--seq")));
  } finally {
    s.cleanup();
  }
});

test("first prompt becomes the title when no session name is set", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, async () => {
  const s = setup();
  try {
    const f = fakePi();
    createHerdrExtension({ env: herdrVars(s.bin), metadataIntervalMs: 0 })(f.pi);
    await f.fire("session_start");
    await waitFor(s.log, (l) => metas(l).length >= 1);
    await f.fire("input", { text: "  refactor the   auth middleware please and a very long tail that exceeds sixty chars " });
    const all = await waitFor(s.log, (l) => metas(l).length >= 2);
    const title = valueOf(metas(all)[1], "--title");
    assert.equal(title.length, 60);
    assert.ok(title.startsWith("refactor the auth middleware please"));
  } finally {
    s.cleanup();
  }
});

test("pure helpers: seq, resume argv, argv builders, cleaning, parsing", { skip: process.platform === "win32" ? "sh herdr stub; Linux/macOS only" : false }, () => {
  let t = 1000;
  const seq = makeSeq(() => t);
  assert.deepEqual([seq(), seq(), seq()], [1000, 1001, 1002]);
  t = 5000;
  assert.equal(seq(), 5000);
  assert.equal(resumeArgv("abc")?.join(" "), "spidair --session abc");
  assert.equal(resumeArgv("abc", "p/m")?.join(" "), "spidair --session abc --model p/m");
  assert.equal(resumeArgv("abc'x"), undefined);
  assert.equal(resumeArgv("a", "b\u0007"), undefined);
  assert.deepEqual(stateArgs("p", "blocked", 5, "m"), [
    "pane", "report-agent", "p", "--source", "spidair", "--agent", "spidair", "--state", "blocked", "--seq", "5", "--message", "m",
  ]);
  assert.equal(clean("a\n\tb", 10), "a b");
  assert.equal(clean("abcdef", 4), "abc…");
  assert.equal(percentOf({ percent: 120 }), 100);
  assert.equal(percentOf("x"), undefined);
  assert.ok(metadataArgs({ pane: "p", seq: 1, displayAgent: "spidair: m" }).includes("--ttl-ms"));
  assert.deepEqual(parseAgents("not json"), []);
  assert.equal(formatAgents([]), "no herdr agents");
});
