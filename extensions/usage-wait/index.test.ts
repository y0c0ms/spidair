import { test, type TestContext } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { UsageWindow } from "../usage/providers.ts";
import { clockTime } from "./logic.ts";
import { USAGE_WAIT_CHANNEL, USAGE_WAIT_MESSAGE, USAGE_WAIT_STATUS, createUsageWait } from "./index.ts";

const NOW = Date.UTC(2026, 10, 25, 12, 0);
const MIN = 60_000;
const HOUR = 3_600_000;
const RATE_LIMIT = '429 {"type":"error","error":{"type":"rate_limit_error","message":"Number of request tokens has exceeded your per-minute rate limit"}}';
const OVERFLOW = "prompt is too long: 213462 tokens > 200000 maximum";

// Each test gets its own user settings file and no repo config: nothing here reads or writes the operator's files.
function isolate(t: TestContext, userSettings?: unknown): string {
  const dir = mkdtempSync(join(tmpdir(), "spidair-usage-wait-"));
  const file = join(dir, "user-settings.json");
  if (userSettings !== undefined) writeFileSync(file, JSON.stringify(userSettings));
  const saved = { user: process.env.SPIDAIR_USER_SETTINGS, config: process.env.SPIDAIR_CONFIG };
  process.env.SPIDAIR_USER_SETTINGS = file;
  process.env.SPIDAIR_CONFIG = join(dir, "config.json");
  t.after(() => {
    restoreEnv("SPIDAIR_USER_SETTINGS", saved.user);
    restoreEnv("SPIDAIR_CONFIG", saved.config);
    rmSync(dir, { recursive: true, force: true });
  });
  return file;
}

function restoreEnv(name: string, value: string | undefined): void {
  if (value === undefined) delete process.env[name];
  else process.env[name] = value;
}

const usageWindow = (resetAt: number, utilizationPct = 100): UsageWindow => ({
  label: "5h window",
  utilizationPct,
  resetsAt: new Date(resetAt).toISOString(),
});

function newCtx(opts: { hasUI?: boolean } = {}) {
  const statuses = new Map<string, string | undefined>();
  const notes: Array<{ text: string; type?: string }> = [];
  return {
    hasUI: opts.hasUI ?? true,
    idle: true,
    isIdle() {
      return this.idle;
    },
    model: { provider: "anthropic", contextWindow: 200_000 },
    ui: {
      setStatus: (key: string, value?: string) => statuses.set(key, value),
      notify: (text: string, type?: string) => notes.push({ text, type }),
    },
    statuses,
    notes,
  };
}
type Ctx = ReturnType<typeof newCtx>;

// A fake pi: the handlers by event name, the one command, the messages sent, and what was published to away.
function harness(opts: { windows?: UsageWindow[]; gate?: Promise<void> } = {}) {
  const handlers = new Map<string, Array<(event: unknown, ctx: Ctx) => unknown>>();
  const commands = new Map<string, { handler: (args: string, ctx: Ctx) => Promise<void> }>();
  const sent: Array<{ message: { customType: string; content: string }; options: { triggerTurn?: boolean } }> = [];
  const published: unknown[] = [];
  let windows = opts.windows ?? [];
  const pi = {
    on: (name: string, fn: (event: unknown, ctx: Ctx) => unknown) => handlers.set(name, [...(handlers.get(name) ?? []), fn]),
    registerCommand: (name: string, c: { handler: (args: string, ctx: Ctx) => Promise<void> }) => commands.set(name, c),
    sendMessage: (message: never, options: never) => sent.push({ message, options }),
    events: {
      emit: (channel: string, d: unknown) => {
        if (channel === USAGE_WAIT_CHANNEL) published.push(d);
      },
    },
  };
  createUsageWait(pi as unknown as ExtensionAPI, {
    usageWindows: async () => {
      await opts.gate;
      return windows;
    },
  });
  return {
    sent,
    published,
    setWindows: (w: UsageWindow[]) => (windows = w),
    emit: (name: string, event: unknown, ctx: Ctx) => Promise.all((handlers.get(name) ?? []).map((fn) => fn(event, ctx))),
    command: (args: string, ctx: Ctx) => commands.get("usage-wait")?.handler(args, ctx) ?? Promise.resolve(),
  };
}
type Harness = ReturnType<typeof harness>;

// The run ends with an error (Pi has given up on its retries), then agent_settled decides.
const endRun = (h: Harness, ctx: Ctx, errorMessage: string) =>
  h.emit("agent_end", { messages: [{ role: "assistant", stopReason: "error", errorMessage }] }, ctx);
const settle = (h: Harness, ctx: Ctx, aborted = false) => h.emit("agent_settled", { aborted }, ctx);
async function limitRun(h: Harness, ctx: Ctx, errorMessage = RATE_LIMIT): Promise<void> {
  await endRun(h, ctx, errorMessage);
  await settle(h, ctx);
}
const countNotes = (ctx: Ctx, pattern: RegExp) => ctx.notes.filter((n) => pattern.test(n.text)).length;

test("a run that ends on a usage limit waits for the reset, the status line counts down, one message resumes", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const resetAt = NOW + 2 * HOUR + 13 * MIN;
  const h = harness({ windows: [usageWindow(resetAt)] });
  const ctx = newCtx();
  await limitRun(h, ctx);
  const resumeAt = resetAt + MIN;
  assert.equal(h.sent.length, 0, "no message while waiting");
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), `usage limit · resuming ${clockTime(resumeAt)} (in 2h14m)`);
  assert.deepEqual(h.published.at(-1), { waiting: true }, "away holds its reminder");

  t.mock.timers.tick(MIN);
  assert.match(ctx.statuses.get(USAGE_WAIT_STATUS) ?? "", / \(in 2h13m\)$/, "refreshed once a minute");
  t.mock.timers.tick(2 * HOUR + 12 * MIN + 59_000);
  assert.equal(h.sent.length, 0, "one second before the resume");
  t.mock.timers.tick(1_000);
  assert.equal(h.sent.length, 1);
  assert.equal(h.sent[0].message.customType, USAGE_WAIT_MESSAGE);
  assert.equal(h.sent[0].options.triggerTurn, true);
  assert.match(h.sent[0].message.content, /usage limit has reset/);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  assert.deepEqual(h.published.at(-1), { waiting: false });
  t.mock.timers.tick(3 * HOUR);
  assert.equal(h.sent.length, 1, "exactly one message");
});

test("context overflow is not a usage limit: the run ends as before, with no wait", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await limitRun(h, ctx, OVERFLOW);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  t.mock.timers.tick(5 * HOUR);
  assert.equal(h.sent.length, 0);
});

test("without an exhausted window, the reset time in the error text is used", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness();
  const ctx = newCtx();
  await limitRun(h, ctx, "429 rate_limit_error: try again in 30 minutes");
  t.mock.timers.tick(30 * MIN + 59_999);
  assert.equal(h.sent.length, 0);
  t.mock.timers.tick(1);
  assert.equal(h.sent.length, 1, "30 minutes plus the 60 s margin");
});

test("with no reset time anywhere the probe waits 15 minutes, then 30, then 60", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness();
  const ctx = newCtx();
  await limitRun(h, ctx);
  t.mock.timers.tick(15 * MIN - 1);
  assert.equal(h.sent.length, 0);
  t.mock.timers.tick(1);
  assert.equal(h.sent.length, 1);
  await limitRun(h, ctx);
  t.mock.timers.tick(30 * MIN - 1);
  assert.equal(h.sent.length, 1);
  t.mock.timers.tick(1);
  assert.equal(h.sent.length, 2);
  await limitRun(h, ctx);
  t.mock.timers.tick(60 * MIN);
  assert.equal(h.sent.length, 3);
});

test("user input cancels the pending resume, noted once; an extension's input does not", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await limitRun(h, ctx);
  await h.emit("input", { source: "extension", text: "x" }, ctx);
  assert.equal(countNotes(ctx, /cancelled/), 0, "an extension's message does not cancel");
  await h.emit("input", { source: "interactive", text: "hello" }, ctx);
  await h.emit("input", { source: "interactive", text: "again" }, ctx);
  assert.equal(countNotes(ctx, /pending resume was cancelled/), 1);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  t.mock.timers.tick(10 * HOUR);
  assert.equal(h.sent.length, 0);
});

test("input during the usage lookup cancels the decision: nothing is scheduled", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  const h = harness({ gate, windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await endRun(h, ctx, RATE_LIMIT);
  const settled = settle(h, ctx);
  await h.emit("input", { source: "interactive", text: "hi" }, ctx);
  release();
  await settled;
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  t.mock.timers.tick(2 * HOUR);
  assert.equal(h.sent.length, 0);
});

test("a reset past the wait cap is only reported", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t, { "usage-wait": { maxWaitHours: 1 } });
  const h = harness({ windows: [usageWindow(NOW + 3 * HOUR)] });
  const ctx = newCtx();
  await limitRun(h, ctx);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  assert.match(ctx.notes.at(-1)?.text ?? "", /not resuming, the reset is at \d\d:\d\d, past the 1 h wait cap\. Continue by hand\./);
  assert.equal(ctx.notes.at(-1)?.type, "warning");
  t.mock.timers.tick(5 * HOUR);
  assert.equal(h.sent.length, 0);
});

test("a limit hit again after each resume repeats the cycle, and stops at 5 resumes", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness();
  const ctx = newCtx();
  const probes = [15 * MIN, 30 * MIN, 60 * MIN, 60 * MIN, 60 * MIN];
  for (let i = 0; i < probes.length; i++) {
    await limitRun(h, ctx);
    t.mock.timers.tick(probes[i]);
    assert.equal(h.sent.length, i + 1, `resume ${i + 1}`);
  }
  await limitRun(h, ctx);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  assert.match(ctx.notes.at(-1)?.text ?? "", /not resuming, the limit was hit again after 5 resumes/);
  t.mock.timers.tick(10 * HOUR);
  assert.equal(h.sent.length, 5, "no sixth resume");
});

test("a resume while the agent is busy sends nothing", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await limitRun(h, ctx);
  ctx.idle = false;
  t.mock.timers.tick(2 * HOUR);
  assert.equal(h.sent.length, 0);
  assert.equal(countNotes(ctx, /agent is busy/), 1);
});

test("without a UI the run is held until the resume, which then starts the next turn", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx({ hasUI: false });
  await endRun(h, ctx, RATE_LIMIT);
  const settled = settle(h, ctx);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(h.sent.length, 0, "the run is still held");
  t.mock.timers.tick(HOUR + MIN);
  await settled;
  assert.equal(h.sent.length, 1);
  assert.equal(h.sent[0].options.triggerTurn, true);
});

test("/usage-wait off is saved and holds across sessions; on turns it back", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  const file = isolate(t);
  const first = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await first.command("off", ctx);
  assert.deepEqual(JSON.parse(readFileSync(file, "utf8")), { "usage-wait": { enabled: false } });
  assert.match(ctx.notes.at(-1)?.text ?? "", /^Usage wait is off/);

  const later = harness({ windows: [usageWindow(NOW + HOUR)] });
  await limitRun(later, ctx);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined, "off: no wait in the new session");
  t.mock.timers.tick(2 * HOUR);
  assert.equal(later.sent.length, 0);

  await later.command("on", ctx);
  assert.deepEqual(JSON.parse(readFileSync(file, "utf8")), { "usage-wait": { enabled: true } });
  await limitRun(later, ctx);
  assert.match(ctx.statuses.get(USAGE_WAIT_STATUS) ?? "", /^usage limit · resuming /);
});

test("/usage-wait shows the pending resume; cancel drops it, and says so when nothing is pending", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await h.command("", ctx);
  assert.match(ctx.notes.at(-1)?.text ?? "", /^Usage wait is on, nothing pending\./);
  await limitRun(h, ctx);
  await h.command("status", ctx);
  assert.match(ctx.notes.at(-1)?.text ?? "", /^Usage wait is on: usage limit · resuming \d\d:\d\d \(in 1h1m\), reset from the usage window\./);
  await h.command("cancel", ctx);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  t.mock.timers.tick(2 * HOUR);
  assert.equal(h.sent.length, 0);
  await h.command("cancel", ctx);
  assert.equal(ctx.notes.at(-1)?.text, "No usage-limit resume is pending.");
});

test("/usage-wait off drops a pending resume at once", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
  isolate(t);
  const h = harness({ windows: [usageWindow(NOW + HOUR)] });
  const ctx = newCtx();
  await limitRun(h, ctx);
  await h.command("off", ctx);
  assert.equal(ctx.statuses.get(USAGE_WAIT_STATUS), undefined);
  assert.deepEqual(h.published.at(-1), { waiting: false });
  t.mock.timers.tick(2 * HOUR);
  assert.equal(h.sent.length, 0);
});
