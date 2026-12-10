import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { CHANNEL, DEFAULTS, install, normalize, STEER_TEXT } from "./index.ts";
import { caseTable, LOOP_LINE, numberedList, prose } from "./fixtures.ts";

type Handler = (event: unknown, ctx: FakeCtx) => unknown;

interface Note {
  message: string;
  type?: string;
}

interface FakeCtx {
  aborts: number;
  abort(): void;
  ui: { notify(message: string, type?: string): void };
  notes: Note[];
}

interface FakePi {
  on(name: string, fn: Handler): void;
  events: { on(): void; emit(channel: string, data: unknown): void };
  registerCommand(name: string, opts: { handler: (args: string, ctx: FakeCtx) => unknown }): void;
  sendUserMessage(text: string): void;
  fire(name: string, event: unknown, ctx: FakeCtx): Promise<void>;
}

interface Harness {
  pi: FakePi;
  bus: { channel: string; data: Record<string, unknown> }[];
  commands: Map<string, { handler: (args: string, ctx: FakeCtx) => unknown }>;
  sent: string[];
  // The fake implements only the methods extensions call. Pi's type is wider.
  api: ExtensionAPI;
}

function makeHarness(now: () => number = Date.now): Harness {
  const handlers = new Map<string, Handler[]>();
  const bus: Harness["bus"] = [];
  const commands: Harness["commands"] = new Map();
  const sent: string[] = [];
  const pi: FakePi = {
    on(name, fn) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events: {
      on() {},
      emit(channel, data) {
        bus.push({ channel, data: data as Record<string, unknown> });
      },
    },
    registerCommand(name, opts) {
      commands.set(name, opts);
    },
    sendUserMessage(text) {
      sent.push(text);
    },
    async fire(name, event, ctx) {
      for (const fn of handlers.get(name) ?? []) await fn(event, ctx);
    },
  };
  const api = pi as unknown as ExtensionAPI;
  install(api, now);
  return { pi, bus, commands, sent, api };
}

function fakeCtx(): FakeCtx {
  const notes: Note[] = [];
  return {
    aborts: 0,
    abort() {
      this.aborts++;
    },
    ui: {
      notify(message, type) {
        notes.push({ message, type });
      },
    },
    notes,
  };
}

// Points the config loader at a temp file with the given namespace values, then starts the session.
async function startSession(h: Harness, config: Record<string, unknown>) {
  const dir = mkdtempSync(join(tmpdir(), "thinking-guard-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ "thinking-guard": config }));
  process.env.SPIDAIR_CONFIG = file;
  await h.pi.fire("session_start", { reason: "startup" }, fakeCtx());
}

async function streamThinking(h: Harness, ctx: FakeCtx, text: string, chunk = 20, clock?: { t: number }) {
  let fed = 0;
  const aborted = ctx.aborts;
  for (let i = 0; i < text.length; i += chunk) {
    if (ctx.aborts > aborted) return fed;
    const delta = text.slice(i, i + chunk);
    if (clock) clock.t += 10;
    await h.pi.fire(
      "message_update",
      { message: { role: "assistant" }, assistantMessageEvent: { type: "thinking_delta", delta, contentIndex: 0 } },
      ctx,
    );
    fed += delta.length;
  }
  return fed;
}

async function startResponse(h: Harness, ctx: FakeCtx) {
  await h.pi.fire("message_start", { message: { role: "assistant" } }, ctx);
}

// Ends a response the way Pi does: message_end, then agent_settled.
async function settle(h: Harness, ctx: FakeCtx, stopReason: string, content: unknown[], aborted: boolean) {
  await h.pi.fire("message_end", { message: { role: "assistant", stopReason, content } }, ctx);
  await h.pi.fire("agent_settled", { aborted }, ctx);
}

async function userPrompt(h: Harness, ctx: FakeCtx) {
  await h.pi.fire("before_agent_start", { messageType: "user", prompt: "go", images: [] }, ctx);
}

// The steer message comes back through before_agent_start as a user run.
async function steerRun(h: Harness, ctx: FakeCtx) {
  await h.pi.fire("before_agent_start", { messageType: "user", prompt: STEER_TEXT, images: [] }, ctx);
}

test("defaults and normalisation keep sane values only", () => {
  assert.deepEqual(normalize(DEFAULTS), DEFAULTS);
  const bad = normalize({ ...DEFAULTS, maxInterventions: -1, loopCheckEveryChars: 0, loopUniqueNgramRatio: 5, maxThinkingTokens: 0 });
  assert.equal(bad.maxInterventions, DEFAULTS.maxInterventions);
  assert.equal(bad.loopCheckEveryChars, DEFAULTS.loopCheckEveryChars);
  assert.equal(bad.loopUniqueNgramRatio, DEFAULTS.loopUniqueNgramRatio);
  assert.equal(bad.maxThinkingTokens, null);
});

test("a looping response is aborted within one check interval and steered once", async () => {
  const h = makeHarness();
  await startSession(h, {});
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  const normal = prose(3000, 11);
  const fedNormal = await streamThinking(h, ctx, normal);
  const fed = fedNormal + (await streamThinking(h, ctx, LOOP_LINE.repeat(200)));
  assert.equal(ctx.aborts, 1);
  assert.ok(fed - normal.length <= 2000 + 20, `aborted ${fed - normal.length} chars into the loop`);
  await settle(h, ctx, "aborted", [], true);
  assert.deepEqual(h.sent, [STEER_TEXT]);
  assert.equal(STEER_TEXT, "Your reasoning is repeating. Decide the next step now and call a tool.");
});

test("normal reasoning and list-like output are never aborted", async () => {
  const cases = [prose(20000, 42), numberedList(20000), caseTable(20000)];
  for (const text of cases) {
    const h = makeHarness();
    await startSession(h, {});
    const ctx = fakeCtx();
    await userPrompt(h, ctx);
    await startResponse(h, ctx);
    await streamThinking(h, ctx, text);
    assert.equal(ctx.aborts, 0);
    assert.deepEqual(ctx.notes, []);
    assert.deepEqual(h.sent, []);
  }
});

test("interventions stop at the per-turn cap and then notify instead of steering", async () => {
  const h = makeHarness();
  await startSession(h, { maxInterventions: 2 });
  const ctx = fakeCtx();

  await userPrompt(h, ctx);
  for (let i = 0; i < 2; i++) {
    await startResponse(h, ctx);
    await streamThinking(h, ctx, LOOP_LINE.repeat(200));
    await settle(h, ctx, "aborted", [], true);
    await steerRun(h, ctx);
  }
  assert.equal(ctx.aborts, 2);
  assert.deepEqual(h.sent, [STEER_TEXT, STEER_TEXT]);

  // Third loop in the same turn: aborted, user told, no more steering.
  await startResponse(h, ctx);
  await streamThinking(h, ctx, LOOP_LINE.repeat(200));
  await settle(h, ctx, "aborted", [], true);
  assert.equal(ctx.aborts, 3);
  assert.equal(h.sent.length, 2);
  assert.match(ctx.notes.at(-1)?.message ?? "", /used up/);

  // A new user prompt starts a new turn with a fresh cap.
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, LOOP_LINE.repeat(200));
  await settle(h, ctx, "aborted", [], true);
  assert.equal(h.sent.length, 3);

  await h.commands.get("thinking-guard")?.handler("", ctx);
  assert.match(ctx.notes.at(-1)?.message ?? "", /Interventions: 3 this session, 1 this turn/);
});

test("a response that stops at the length limit with only thinking is steered once and reported", async () => {
  const h = makeHarness();
  await startSession(h, {});
  const ctx = fakeCtx();
  const thinking = prose(7000, 5);

  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, thinking);
  await settle(h, ctx, "length", [{ type: "thinking", thinking }], false);
  assert.deepEqual(h.sent, [STEER_TEXT]);
  const note = ctx.notes.at(-1)?.message ?? "";
  assert.match(note, /output limit/);
  assert.match(note, /2000 thinking tokens/);
  assert.equal(ctx.aborts, 0);

  // Same turn, second length stop: reported again, not steered again.
  await steerRun(h, ctx);
  await startResponse(h, ctx);
  await settle(h, ctx, "length", [{ type: "thinking", thinking }], false);
  assert.equal(h.sent.length, 1);
  assert.match(ctx.notes.at(-1)?.message ?? "", /Not steering again/);
});

test("a length stop that produced text or a tool call is left alone", async () => {
  const h = makeHarness();
  await startSession(h, {});
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await settle(h, ctx, "length", [{ type: "thinking", thinking: prose(7000, 6) }, { type: "text", text: "partial answer" }], false);
  await settle(h, ctx, "length", [{ type: "thinking", thinking: prose(7000, 6) }, { type: "toolCall", id: "1", name: "read", arguments: {} }], false);
  assert.deepEqual(h.sent, []);
  assert.deepEqual(ctx.notes, []);
});

test("a thinking budget aborts and steers when exceeded", async () => {
  const h = makeHarness();
  await startSession(h, { maxThinkingTokens: 1000 });
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, prose(6000, 8));
  assert.equal(ctx.aborts, 1);
  assert.match(ctx.notes[0]?.message ?? "", /1000-token budget/);
  await settle(h, ctx, "aborted", [], true);
  assert.deepEqual(h.sent, [STEER_TEXT]);
});

test("unlimited thinking never aborts on size alone", async () => {
  const h = makeHarness();
  await startSession(h, {});
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, prose(60000, 9));
  assert.equal(ctx.aborts, 0);
});

test("the guard does nothing when disabled", async () => {
  const h = makeHarness();
  await startSession(h, { enabled: false });
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, LOOP_LINE.repeat(200));
  await settle(h, ctx, "aborted", [], true);
  assert.equal(ctx.aborts, 0);
  assert.deepEqual(h.sent, []);
  assert.deepEqual(h.bus, []);
});

test("token counts are published on spidair:thinking, throttled and flagged as estimates", async () => {
  const clock = { t: 0 };
  const h = makeHarness(() => clock.t);
  await startSession(h, {});
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  const text = prose(3500, 21);
  await streamThinking(h, ctx, text, 20, clock);
  clock.t += 10;
  await h.pi.fire(
    "message_update",
    { message: { role: "assistant" }, assistantMessageEvent: { type: "thinking_end", contentIndex: 0, content: text } },
    ctx,
  );
  const events = h.bus.filter((e) => e.channel === CHANNEL).map((e) => e.data);
  assert.ok(events.length > 1 && events.length < 175, `expected throttled publishes, got ${events.length}`);
  assert.ok(events.every((e) => e.estimate === true));
  assert.ok(events.every((e, i) => i === 0 || Number(e.tokens) >= Number(events[i - 1]?.tokens)));
  const last = events.at(-1);
  assert.equal(last?.active, false);
  assert.equal(last?.tokens, Math.round(text.length / 3.5));
  assert.ok(events.some((e) => e.active === true));
  assert.ok(Number(last?.perSecond) > 0);
});

test("the /thinking-guard command reports tokens, interventions and the longest thinking", async () => {
  const h = makeHarness();
  await startSession(h, {});
  const ctx = fakeCtx();
  await userPrompt(h, ctx);
  await startResponse(h, ctx);
  await streamThinking(h, ctx, LOOP_LINE.repeat(200));
  await settle(h, ctx, "aborted", [], true);
  await h.commands.get("thinking-guard")?.handler("", ctx);
  const msg = ctx.notes.at(-1)?.message ?? "";
  assert.match(msg, /Interventions: 1 this session, 1 this turn/);
  assert.match(msg, /Longest thinking: \d+ tokens \(estimate\)/);
});
