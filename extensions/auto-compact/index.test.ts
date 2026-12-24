import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import autoCompact from "./index.ts";

type Notice = { message: string; type?: string };
type Ctx = {
  tokens: number | null;
  window: number;
  compacts: number;
  compactOptions: { onError?: (err: Error) => void } | undefined;
  notices: Notice[];
  getContextUsage: () => { tokens: number | null; contextWindow: number; percent: number | null };
  model: { contextWindow: number };
  compact: (options?: { onError?: (err: Error) => void }) => void;
  ui: { notify: (message: string, type?: string) => void };
};

function newCtx(tokens: number | null, window = 1_000_000): Ctx {
  const ctx: Ctx = {
    tokens,
    window,
    compacts: 0,
    compactOptions: undefined,
    notices: [],
    getContextUsage: () => ({ tokens: ctx.tokens, contextWindow: ctx.window, percent: null }),
    get model() {
      return { contextWindow: ctx.window };
    },
    compact: (options) => {
      ctx.compacts += 1;
      ctx.compactOptions = options;
    },
    ui: { notify: (message, type) => ctx.notices.push({ message, type }) },
  };
  return ctx;
}

// A fake pi: records the handlers by event name and the one command. Pi's runner calls each handler with (event, ctx).
function loadExtension() {
  const handlers = new Map<string, Array<(event: unknown, ctx: Ctx) => unknown>>();
  const commands = new Map<string, { handler: (args: string, ctx: Ctx) => Promise<void> }>();
  const pi = {
    on: (name: string, fn: (event: unknown, ctx: Ctx) => unknown) => {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    registerCommand: (name: string, options: { handler: (args: string, ctx: Ctx) => Promise<void> }) => {
      commands.set(name, options);
    },
  } as unknown as ExtensionAPI;
  autoCompact(pi);
  const emit = (name: string, ctx: Ctx): void => {
    for (const fn of handlers.get(name) ?? []) fn({}, ctx);
  };
  const command = commands.get("auto-compact");
  if (!command) throw new Error("auto-compact command not registered");
  return { emit, run: (args: string, ctx: Ctx) => command.handler(args, ctx) };
}

// The user settings for this test: SPIDAIR_USER_SETTINGS points at a temp file, so no test touches the real one.
function configFile(tokens: number | null | undefined): string {
  const file = join(mkdtempSync(join(tmpdir(), "spidair-auto-compact-")), "config.json");
  writeFileSync(file, JSON.stringify(tokens === undefined ? {} : { "auto-compact": { tokens } }));
  process.env.SPIDAIR_USER_SETTINGS = file;
  return file;
}

const saved = (file: string): unknown => (JSON.parse(readFileSync(file, "utf8"))["auto-compact"] as { tokens: unknown }).tokens;

test("/auto-compact 800k saves the size in the user config and says what applies", async () => {
  const file = configFile(undefined);
  const { run } = loadExtension();
  const ctx = newCtx(null);
  await run("800k", ctx);
  assert.equal(saved(file), 800_000);
  const [notice] = ctx.notices;
  assert.equal(notice.type, "info");
  assert.match(notice.message, /^Auto-compacts at 800,000 tokens on: .*claude-opus-5-5 \(window 1,000,000\)/);
  assert.match(notice.message, /models with a smaller window use Pi's default/);
  assert.match(notice.message, /Other sessions pick it up at their next start; this session follows it live\./);
});

test("each size form reaches the same saved value", async () => {
  const file = configFile(undefined);
  const { run } = loadExtension();
  for (const [arg, expected] of [
    ["800000", 800_000],
    ["800_000", 800_000],
    ["1.2m", 1_200_000],
  ] as const) {
    await run(arg, newCtx(null));
    assert.equal(saved(file), expected, arg);
  }
});

test("/auto-compact off saves null: Pi's default", async () => {
  const file = configFile(800_000);
  const { run } = loadExtension();
  const ctx = newCtx(null);
  await run("off", ctx);
  assert.equal(saved(file), null);
  assert.match(ctx.notices[0].message, /Auto-compact is off: every model uses Pi's default threshold/);
});

test("/auto-compact status shows the saved size and changes nothing", async () => {
  const file = configFile(800_000);
  const { run } = loadExtension();
  const ctx = newCtx(null);
  await run("", ctx);
  assert.match(ctx.notices[0].message, /^Auto-compacts at 800,000 tokens/);
  assert.equal(saved(file), 800_000);
});

test("bad input is an error notice and the saved value is kept", async () => {
  const file = configFile(800_000);
  const { run } = loadExtension();
  for (const bad of ["lots", "0", "800,000"]) {
    const ctx = newCtx(null);
    await run(bad, ctx);
    assert.equal(ctx.notices[0].type, "error", bad);
    assert.match(ctx.notices[0].message, /is not a size: use 800000, 800_000, 800k or 1\.2m, or off, or status/);
    assert.equal(ctx.compacts, 0);
  }
  assert.equal(saved(file), 800_000);
});

test("live: compacts once when the context reaches the size, and only once the agent is idle", () => {
  configFile(800_000);
  const { emit } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);

  ctx.tokens = 799_999;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 0, "below the size");

  ctx.tokens = 800_000;
  emit("turn_end", ctx);
  assert.equal(ctx.compacts, 0, "a turn_end inside a run does not compact: ctx.compact() would abort the run");
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1, "the idle boundary compacts");

  ctx.tokens = 900_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1, "no second request until the next session_compact");
});

test("live: a tool loop past the size is not interrupted; the compaction waits for the run to settle", () => {
  configFile(800_000);
  const { emit } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);
  ctx.tokens = 820_000;
  emit("turn_end", ctx);
  emit("turn_end", ctx);
  emit("turn_end", ctx);
  assert.equal(ctx.compacts, 0);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1);
});

test("live: after session_compact the next crossing compacts again", () => {
  configFile(800_000);
  const { emit } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);
  ctx.tokens = 800_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  emit("session_compact", ctx);
  ctx.tokens = 830_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 2);
});

test("live: no compaction when the model's window is not larger than the size", () => {
  configFile(800_000);
  const { emit } = loadExtension();
  const ctx = newCtx(null, 500_000);
  emit("session_start", ctx);
  ctx.tokens = 850_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 0);
});

test("live: unset means Pi's own threshold only, and unknown usage never compacts", () => {
  configFile(null);
  const { emit } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);
  ctx.tokens = 1_500_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 0, "unset");

  configFile(800_000);
  const other = loadExtension();
  const ctx2 = newCtx(null);
  other.emit("session_start", ctx2);
  ctx2.tokens = null;
  other.emit("turn_end", ctx2);
  other.emit("agent_settled", ctx2);
  assert.equal(ctx2.compacts, 0, "usage unknown right after compaction");
});

test("live: the command changes the size of this session at once", async () => {
  configFile(undefined);
  const { emit, run } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);
  await run("800k", ctx);
  ctx.tokens = 800_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1);
  await run("off", ctx);
  ctx.tokens = 900_000;
  emit("session_compact", ctx);
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1, "off: no more live compaction");
});

test("live: a failed compaction is reported, and the session does not retry it on every turn", () => {
  configFile(800_000);
  const { emit } = loadExtension();
  const ctx = newCtx(null);
  emit("session_start", ctx);
  ctx.tokens = 800_000;
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  ctx.compactOptions?.onError?.(new Error("provider timeout"));
  assert.deepEqual(ctx.notices, [{ message: "auto-compact failed: provider timeout", type: "error" }]);
  emit("turn_end", ctx);
  emit("agent_settled", ctx);
  assert.equal(ctx.compacts, 1);
});
