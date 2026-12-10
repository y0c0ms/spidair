import { test, afterEach, type TestContext } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createServer, type Server } from "node:http";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { collectRows, type SettingRow } from "../_shared/settings-page.ts";
import subagentsBridge, { MODEL_STATE_CHANNEL, SWARM_CHANNEL, SWARM_COUNT_CHANNEL } from "./index.ts";

type Handler = (event: unknown, ctx: unknown) => unknown;
type Listener = (data: unknown) => void;

// The event bus of the fake pi. Shared by the bridge and the fake package.
interface FakeEvents {
  on(channel: string, fn: Listener): () => void;
  emit(channel: string, data?: unknown): void;
}

// A pi stand-in: an in-memory event bus and the lifecycle handlers. fire() calls every handler of one event.
function fakePi() {
  const listeners = new Map<string, Listener[]>();
  const handlers = new Map<string, Handler[]>();
  const published: { channel: string; data: unknown }[] = [];
  const events: FakeEvents = {
    on(channel, fn) {
      listeners.set(channel, [...(listeners.get(channel) ?? []), fn]);
      return () => listeners.set(channel, (listeners.get(channel) ?? []).filter((f) => f !== fn));
    },
    emit(channel, data) {
      published.push({ channel, data });
      for (const fn of listeners.get(channel) ?? []) fn(data);
    },
  };
  const pi = {
    events,
    on(name: string, fn: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
  };
  return {
    pi: pi as unknown as ExtensionAPI,
    events,
    published,
    listeners: (channel: string) => listeners.get(channel) ?? [],
    async fire(name: string, event: unknown = {}, ctx: unknown = {}): Promise<unknown> {
      let last: unknown;
      for (const fn of handlers.get(name) ?? []) last = await fn(event, ctx);
      return last;
    },
  };
}

// The block answer of the tool_call hook. Undefined when the call may run.
function blockReason(result: unknown): string | undefined {
  if (result === null || typeof result !== "object" || !("block" in result) || result.block !== true) return undefined;
  return "reason" in result && typeof result.reason === "string" ? result.reason : "";
}

const dirs: string[] = [];
const servers: Server[] = [];

afterEach(async () => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  for (const s of servers.splice(0)) {
    const { promise, resolve } = Promise.withResolvers<void>();
    s.close(() => resolve());
    await promise;
  }
  delete process.env.SPIDAIR_CODING_AGENT_DIR;
  delete process.env.SPIDAIR_CONFIG;
});

// A temp agent dir and spidair config (node-guard nodes and models). Sets the env lines the bridge reads.
function setup(nodeUrl = "http://127.0.0.1:1") {
  const dir = mkdtempSync(join(tmpdir(), "spidair-bridge-"));
  dirs.push(dir);
  const agentDir = join(dir, "agent");
  mkdirSync(agentDir, { recursive: true });
  const config = join(dir, "config.json");
  writeFileSync(config, JSON.stringify({
    "node-guard": {
      nodes: { workstation: { url: nodeUrl, localProviders: ["llama-swap"] } },
      models: { "qwen3.8-27b": { vramMiB: 14000 }, "qwen3.6-35b-fast": { vramMiB: 14500 } },
    },
    subagents: { mode: "flat" },
  }));
  process.env.SPIDAIR_CODING_AGENT_DIR = agentDir;
  process.env.SPIDAIR_CONFIG = config;
  return { agentDir };
}

// A fake pi-subagents: answers each status request at once with the reply status() gives. Returns the methods it saw.
function fakePackage(events: FakeEvents, status: () => unknown): string[] {
  const methods: string[] = [];
  events.on("subagents:rpc:v1:request", (raw) => {
    const req = raw as { requestId: string; method: string };
    methods.push(req.method);
    events.emit(`subagents:rpc:v1:reply:${req.requestId}`, { version: 1, requestId: req.requestId, success: true, data: status() });
  });
  return methods;
}

// Debounce is 250 ms and the RPC timeout 5 s. Mock timers make both deterministic: tick() runs what is due.
const DEBOUNCE_TICK = 300;

// Spins on setImmediate (the mocked timers stand still) for up to ms of real time, until check() holds. The sweep runs
// git in child processes, which take real time, and Date is mocked in the tests that sweep, so the deadline is real time.
async function until(check: () => boolean, ms = 15_000): Promise<boolean> {
  const end = performance.now() + ms;
  for (;;) {
    if (check()) return true;
    if (performance.now() > end) return false;
    await new Promise((r) => setImmediate(r));
  }
}

test("the counts from the status reply reach the mascot and the status line", (t: TestContext) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  const methods = fakePackage(h.events, () => ({ fleet: { totalActive: 2, entries: [{}, {}] }, asyncSnapshot: { runs: [{ state: "running", steps: [{ activityState: "needs_attention" }] }] } }));
  void h.fire("session_start");
  t.mock.timers.tick(DEBOUNCE_TICK);
  assert.deepEqual(methods, ["status"]);
  assert.deepEqual(h.published.filter((p) => p.channel === SWARM_COUNT_CHANNEL).at(-1)?.data, { total: 2, running: 1, blocked: 1 });
  assert.deepEqual(h.published.filter((p) => p.channel === SWARM_CHANNEL).at(-1)?.data, { waiting: true });
});

test("job events in one debounce window make one status call, and an unchanged count is not published again", (t: TestContext) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  const methods = fakePackage(h.events, () => ({ fleet: { totalActive: 1 } }));
  void h.fire("session_start");
  t.mock.timers.tick(DEBOUNCE_TICK);
  const countPublishes = () => h.published.filter((p) => p.channel === SWARM_COUNT_CHANNEL).length;
  const before = countPublishes();
  h.events.emit("subagent:jobs-changed", { version: 1 });
  h.events.emit("subagent:jobs-changed", { version: 1 });
  t.mock.timers.tick(DEBOUNCE_TICK);
  assert.equal(methods.length, 2, "start, then one call for the two job events");
  assert.equal(countPublishes(), before, "same counts: nothing new is published");
});

test("with no children the mascot waits for nothing", (t: TestContext) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  fakePackage(h.events, () => ({ fleet: { totalActive: 0, entries: [] } }));
  void h.fire("session_start");
  t.mock.timers.tick(DEBOUNCE_TICK);
  assert.deepEqual(h.published.filter((p) => p.channel === SWARM_CHANNEL).at(-1)?.data, { waiting: false });
});

test("settings rows: mode, depth, spawn caps, concurrency and budget; a change rewrites the package config and settings", () => {
  const { agentDir } = setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  const rows = collectRows();
  assert.deepEqual(rows.map((r) => r.id), [
    "subagents.mode", "subagents.maxDepth", "subagents.maxSpawnsPerRun", "subagents.maxSpawnsPerSession",
    "subagents.maxActiveRuns", "subagents.globalConcurrency", "subagents.tokenBudget",
  ]);
  const mode = rows[0];
  assert.equal(mode.value(), "flat");
  mode.set("lead");
  assert.equal(mode.value(), "lead");
  const cfg = JSON.parse(readFileSync(join(agentDir, "extensions", "subagent", "config.json"), "utf8"));
  assert.equal(cfg.maxSubagentDepth, 2, "lead is depth 2 for the next session");
  const settings = JSON.parse(readFileSync(join(agentDir, "settings.json"), "utf8"));
  assert.ok(settings.subagents.agentOverrides.delegate.tools.includes("subagent"));
  rows.find((r) => r.id === "subagents.tokenBudget")?.set(250000);
  const budgeted = JSON.parse(readFileSync(join(agentDir, "extensions", "subagent", "config.json"), "utf8"));
  assert.deepEqual(budgeted.usageBudget, { tokens: { hard: 250000 } });
  assert.equal(rows.find((r) => r.id === "subagents.maxDepth")?.warn?.(3), "depth above 2 is not tested");
});

test("the GPU gate blocks a different heavy local child, from the channel state, and allows cloud and the same model", async () => {
  setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  h.events.emit(MODEL_STATE_CHANNEL, { state: "ready", detail: "qwen3.8-27b", model: "qwen3.8-27b" });
  const blocked = blockReason(await h.fire("tool_call", { toolName: "subagent", input: { agent: "scout", task: "x", model: "llama-swap/qwen3.6-35b-fast" } }));
  assert.match(blocked ?? "", /qwen3\.8-27b is already loaded/);
  assert.equal(await h.fire("tool_call", { toolName: "subagent", input: { agent: "scout", task: "x", model: "llama-swap/qwen3.8-27b" } }), undefined);
  assert.equal(await h.fire("tool_call", { toolName: "subagent", input: { agent: "scout", task: "x", model: "anthropic/claude-sonnet-5-5" } }), undefined);
  assert.equal(await h.fire("tool_call", { toolName: "bash", input: { command: "ls" } }), undefined, "other tools are not gated here");
});

test("a worktree launch from a folder that is not a repo is blocked with the folder, or moved to the repo the task names", async (t: TestContext) => {
  setup();
  // The temp dir may sit inside a checkout: git must not find that repo above the test folders.
  const ceiling = process.env.GIT_CEILING_DIRECTORIES;
  process.env.GIT_CEILING_DIRECTORIES = tmpdir();
  t.after(() => {
    if (ceiling === undefined) delete process.env.GIT_CEILING_DIRECTORIES;
    else process.env.GIT_CEILING_DIRECTORIES = ceiling;
  });
  const parent = mkdtempSync(join(tmpdir(), "spidair-bridge-nogit-"));
  dirs.push(parent);
  const h = fakePi();
  subagentsBridge(h.pi);
  const blocked = blockReason(await h.fire("tool_call", { toolName: "subagent", input: { agent: "worker", task: "x", worktree: true } }, { cwd: parent }));
  assert.match(blocked ?? "", /worktree isolation needs a git repository/);
  assert.ok((blocked ?? "").includes(parent), "the reason names the folder");
  const repo = join(parent, "myrepo");
  mkdirSync(repo);
  execFileSync("git", ["-C", repo, "init", "-q"]);
  const input: Record<string, unknown> = { agent: "worker", task: "Repo: myrepo. Fix it.", worktree: true };
  assert.equal(await h.fire("tool_call", { toolName: "subagent", input }, { cwd: parent }), undefined);
  assert.equal(String(input.cwd).replace(/\\/g, "/").toLowerCase(), repo.replace(/\\/g, "/").toLowerCase(), "cwd set to the named repo");
});

test("the GPU gate reads the node when the channel has reported nothing, and fails closed when the node does not answer", async () => {
  const server = createServer((_req, res) => {
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ running: [{ model: "qwen3.8-27b", state: "ready" }] }));
  });
  servers.push(server);
  const listening = Promise.withResolvers<void>();
  server.listen(0, "127.0.0.1", () => listening.resolve());
  await listening.promise;
  const port = (server.address() as { port: number }).port;
  setup(`http://127.0.0.1:${port}`);
  const h = fakePi();
  subagentsBridge(h.pi);
  const probed = blockReason(await h.fire("tool_call", { toolName: "subagent", input: { agent: "scout", model: "llama-swap/qwen3.6-35b-fast" } }));
  assert.match(probed ?? "", /qwen3\.8-27b is already loaded on workstation/);

  setup("http://127.0.0.1:1");
  const h2 = fakePi();
  subagentsBridge(h2.pi);
  const down = blockReason(await h2.fire("tool_call", { toolName: "subagent", input: { agent: "scout", model: "llama-swap/qwen3.6-35b-fast" } }));
  assert.match(down ?? "", /GPU state could not be read/);
});

test("after shutdown the bridge stops asking for status", (t: TestContext) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  setup();
  const h = fakePi();
  subagentsBridge(h.pi);
  const methods = fakePackage(h.events, () => ({ fleet: { totalActive: 0 } }));
  void h.fire("session_start");
  t.mock.timers.tick(DEBOUNCE_TICK);
  void h.fire("session_shutdown");
  h.events.emit("subagent:jobs-changed", { version: 1 });
  t.mock.timers.tick(DEBOUNCE_TICK);
  assert.equal(methods.length, 1);
});

test("the worktree sweep runs at most once a minute, and a merge inside that minute sweeps at the next slot", async (t: TestContext) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  setup();
  // A child never sweeps: this test drives the parent side.
  const child = process.env.PI_SUBAGENT_CHILD;
  delete process.env.PI_SUBAGENT_CHILD;
  t.after(() => {
    if (child !== undefined) process.env.PI_SUBAGENT_CHILD = child;
  });
  const root = mkdtempSync(join(tmpdir(), "spidair-bridge-sweep-"));
  dirs.push(root);
  const repo = join(root, "repo");
  mkdirSync(repo);
  const git = (...args: string[]): string => execFileSync("git", ["-C", repo, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  git("init", "-q", "-b", "main");
  writeFileSync(join(repo, "a.txt"), "a\n");
  git("add", ".");
  git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init");
  git("branch", "pi-subagents/first", "main");

  const notes: string[] = [];
  const h = fakePi();
  subagentsBridge(h.pi);
  void h.fire("session_start", {}, { cwd: repo, hasUI: true, ui: { notify: (msg: string) => notes.push(msg) } });
  t.mock.timers.tick(3000);
  assert.ok(await until(() => notes.length > 0), "the first sweep reported the merged branch");
  assert.match(notes[0], /deleted merged branch pi-subagents\/first/);

  // A merged branch the next sweep would remove, announced through a job change 3 s later.
  git("branch", "pi-subagents/second", "main");
  h.events.emit("subagent:jobs-changed", { version: 1 });
  t.mock.timers.tick(3000);
  assert.equal(await until(() => notes.length > 1, 500), false, "inside the minute the change waits instead of sweeping");

  t.mock.timers.tick(60_000);
  assert.ok(await until(() => notes.length > 1), "the held sweep ran at the next slot");
  assert.match(notes[1], /deleted merged branch pi-subagents\/second/);
});
