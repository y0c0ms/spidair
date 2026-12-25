import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import extension, { parseConfig, resolveStyle, STATS_CHANNEL } from "./index.ts";
import { countMarkers } from "./markers.ts";
import type { CacheStat } from "./prefix.ts";

interface FakeCtx {
  model: { api: string; id: string; provider: string; compat?: unknown };
  hasUI: boolean;
  ui: { notify(message: string, type?: string): void };
}

type Handler = (event: unknown, ctx: FakeCtx) => unknown;
type Command = { handler: (args: string, ctx: FakeCtx) => Promise<void> | void };

// Fake pi with only the parts this extension uses. Handlers chain like Pi does: a returned value
// becomes the event payload for the next handler.
function fakePi() {
  const handlers = new Map<string, Handler[]>();
  const commands = new Map<string, Command>();
  const bus = new Map<string, Array<(d: unknown) => void>>();
  const emitted: Array<{ channel: string; data: unknown }> = [];
  const api = {
    on(name: string, h: Handler) {
      handlers.set(name, [...(handlers.get(name) ?? []), h]);
    },
    registerCommand(name: string, opts: Command) {
      commands.set(name, opts);
    },
    events: {
      on(channel: string, h: (d: unknown) => void) {
        bus.set(channel, [...(bus.get(channel) ?? []), h]);
        return () => {};
      },
      emit(channel: string, data: unknown) {
        emitted.push({ channel, data });
        for (const h of bus.get(channel) ?? []) h(data);
      },
    },
  };
  async function fire(name: string, event: unknown, ctx: FakeCtx): Promise<unknown> {
    let current = event;
    let result: unknown;
    for (const h of handlers.get(name) ?? []) {
      const r = await h(current, ctx);
      if (r !== undefined) {
        result = r;
        current = { ...(current as object), payload: r };
      }
    }
    return result;
  }
  return { api, fire, commands, emitted };
}

function fakeCtx(api = "anthropic-messages", id = "claude-opus", provider = "test") {
  const notes: Array<{ message: string; type?: string }> = [];
  const ctx: FakeCtx = {
    model: { api, id, provider },
    hasUI: true,
    ui: {
      notify(message: string, type?: string) {
        notes.push({ message, type });
      },
    },
  };
  return { ctx, notes };
}

// Writes a config file for this test and loads the extension with it.
function load(cfg: Record<string, unknown> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "spidair-cache-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ "cache-control": cfg }));
  process.env.SPIDAIR_CONFIG = file;
  const fake = fakePi();
  // The fake implements only the members the extension calls.
  extension(fake.api as unknown as ExtensionAPI);
  return fake;
}

const SYSTEM = "s".repeat(12000);
const TOOLS = [
  { name: "read", input_schema: { type: "object" } },
  { name: "bash", input_schema: { type: "object" } },
];
const USER = { role: "user", content: "hello" };
const REPLY = { role: "assistant", content: [{ type: "text", text: "hi" }] };

function anthropicReq(messages: unknown[], over: Record<string, unknown> = {}): Record<string, unknown> {
  return { model: "claude-opus", max_tokens: 100, system: SYSTEM, tools: TOOLS, messages, ...over };
}

function usageMessage(input: number, cacheRead: number, cacheWrite: number) {
  return {
    type: "message_end",
    message: { role: "assistant", model: "claude-opus", usage: { input, output: 5, cacheRead, cacheWrite } },
  };
}

test("parseConfig fills defaults and rejects invalid values", () => {
  assert.deepEqual(parseConfig({}), { cachingStyle: "auto", maxBreakpoints: 4, warn: true });
  assert.deepEqual(parseConfig({ cachingStyle: "bogus", maxBreakpoints: 9, warn: false }), {
    cachingStyle: "auto",
    maxBreakpoints: 4,
    warn: false,
  });
  assert.equal(parseConfig({ maxBreakpoints: -3 }).maxBreakpoints, 0);
});

test("resolveStyle: auto picks markers only for anthropic-messages", () => {
  assert.equal(resolveStyle("auto", "anthropic-messages"), "anthropic-markers");
  assert.equal(resolveStyle("auto", "openai-completions"), "prefix-cache");
  assert.equal(resolveStyle("auto", undefined), "prefix-cache");
  assert.equal(resolveStyle("prefix-cache", "anthropic-messages"), "prefix-cache");
  assert.equal(resolveStyle("anthropic-markers", "openai-completions"), "anthropic-markers");
  assert.equal(resolveStyle("none", "anthropic-messages"), "none");
});

test("a big Anthropic model gets markers once, and a second pass adds nothing", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx();
  const out = await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  assert.equal(countMarkers(out), 3);
  assert.equal(notes.length, 0);
  assert.equal(await fire("before_provider_request", { payload: out }, ctx), undefined);
});

test("markers are capped at maxBreakpoints from config", async () => {
  const { fire } = load({ maxBreakpoints: 2 });
  const { ctx } = fakeCtx();
  const out = await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  assert.equal(countMarkers(out), 2);
});

test("a local model gets no markers, only the stability check", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx("openai-completions", "qwen-local");
  const messages: unknown[] = [{ role: "system", content: SYSTEM }, USER];
  const tools = [{ type: "function", function: { name: "read", parameters: {} } }];
  const out = await fire("before_provider_request", { payload: { model: "qwen-local", messages, tools } }, ctx);
  assert.equal(out, undefined);
  const second = await fire(
    "before_provider_request",
    { payload: { model: "qwen-local", messages: [...messages, REPLY, { role: "user", content: "again" }], tools } },
    ctx,
  );
  assert.equal(second, undefined);
  assert.equal(notes.length, 0);
});

test("a local model with a changed system prompt still gets the bust warning", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx("openai-completions", "qwen-local");
  const tools = [{ type: "function", function: { name: "read", parameters: {} } }];
  await fire("before_provider_request", { payload: { model: "m", messages: [{ role: "system", content: SYSTEM }, USER], tools } }, ctx);
  await fire("before_provider_request", { payload: { model: "m", messages: [{ role: "system", content: SYSTEM + "!" }, USER], tools } }, ctx);
  assert.equal(notes.length, 1);
  assert.match(notes[0].message, /message 0 of 2 \(system\) changed \(first difference/);
});

test("editing the system prompt warns once with the reason and the reprocessed tokens", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY]) }, ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY], { system: SYSTEM + "!" }) }, ctx);
  assert.equal(notes.length, 1);
  assert.equal(notes[0].type, "warning");
  assert.match(notes[0].message, /system prompt changed/);
  assert.match(notes[0].message, /About \d{4,} tokens will be reprocessed/);

  // The same request again is not a new bust.
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY], { system: SYSTEM + "!" }) }, ctx);
  assert.equal(notes.length, 1);
});

test("a large string user message that gets a marker does not look changed on the next turn", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx();
  const first = { role: "user", content: "h".repeat(8000) };
  const out = await fire("before_provider_request", { payload: anthropicReq([first]) }, ctx);
  assert.equal(countMarkers(out), 3);
  await fire("before_provider_request", { payload: anthropicReq([first, REPLY, { role: "user", content: "next" }]) }, ctx);
  assert.equal(notes.length, 0);
});

test("a normal append does not warn", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY, { role: "user", content: "next" }]) }, ctx);
  assert.equal(notes.length, 0);
});

test("warn false keeps the bust in the stats without a notification", async () => {
  const { fire, emitted } = load({ warn: false });
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
  assert.equal(notes.length, 0);
  await fire("message_end", usageMessage(10, 0, 4000), ctx);
  assert.equal(emitted.length, 1);
  const stat = emitted[0].data as CacheStat;
  assert.match(stat.bust?.reason ?? "", /system prompt changed/);
});

test("cachingStyle none disables markers and the stability warning", async () => {
  const { fire } = load({ cachingStyle: "none" });
  const { ctx, notes } = fakeCtx();
  assert.equal(await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx), undefined);
  await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
  assert.equal(notes.length, 0);
});

test("cachingStyle prefix-cache on an Anthropic model adds no markers", async () => {
  const { fire } = load({ cachingStyle: "prefix-cache" });
  const { ctx } = fakeCtx();
  assert.equal(await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx), undefined);
});

test("assistant usage is published on the bus with the hit rate", async () => {
  const { fire, emitted } = load();
  const { ctx } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("message_end", usageMessage(100, 900, 0), ctx);
  assert.equal(emitted.length, 1);
  assert.equal(emitted[0].channel, STATS_CHANNEL);
  const stat = emitted[0].data as CacheStat;
  assert.equal(stat.hitPct, 90);
  assert.equal(stat.input, 100);
  assert.equal(stat.cacheRead, 900);
  assert.equal(stat.bust, undefined);
});

test("user messages do not produce stats", async () => {
  const { fire, emitted } = load();
  const { ctx } = fakeCtx();
  await fire("message_end", { type: "message_end", message: { role: "user", content: "hi" } }, ctx);
  assert.equal(emitted.length, 0);
});

test("a zero-token response reports no hit rate", async () => {
  const { fire, emitted } = load();
  const { ctx } = fakeCtx();
  await fire("message_end", usageMessage(0, 0, 0), ctx);
  assert.equal((emitted[0].data as CacheStat).hitPct, null);
});

test("/cache lists the last 10 requests with hit rate and busts", async () => {
  const { fire, commands } = load();
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("message_end", usageMessage(100, 900, 0), ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
  await fire("message_end", usageMessage(0, 0, 4000), ctx);
  for (let i = 0; i < 10; i++) {
    // The edited system prompt stays in place, so these requests are not busts.
    await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
    await fire("message_end", usageMessage(10, 990, 0), ctx);
  }
  await commands.get("cache")?.handler("", ctx);
  const last = notes[notes.length - 1];
  assert.equal(last.type, "info");
  assert.match(last.message, /last 10 requests/);
  assert.match(last.message, /Total 12 requests, 1 busts/);
  assert.equal(last.message.split("\n").filter((l) => l.startsWith("#")).length, 10);
  assert.doesNotMatch(last.message, /BUST/, "the bust was older than the last 10 requests");
});

test("/cache shows a bust among the recent requests", async () => {
  const { fire, commands } = load();
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("message_end", usageMessage(100, 900, 0), ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
  await fire("message_end", usageMessage(0, 0, 4000), ctx);
  await commands.get("cache")?.handler("", ctx);
  const text = notes[notes.length - 1].message;
  assert.match(text, /hit rate 18\.0%/);
  assert.match(text, /BUST: system prompt changed/);
});

test("/cache before any request says so", async () => {
  const { commands } = load();
  const { ctx, notes } = fakeCtx();
  await commands.get("cache")?.handler("", ctx);
  assert.match(notes[0].message, /no requests recorded yet/);
});

test("session_start resets the fingerprint, so the next request is not compared with the last session", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER]) }, ctx);
  await fire("session_start", { reason: "new" }, ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER], { system: SYSTEM + "!" }) }, ctx);
  assert.equal(notes.length, 0);
});

// Pi's anthropic-messages marks the system prompt, the last tool and the last user message itself
// (pi-ai anthropic-messages.js, buildParams and convertMessages). The extension must see those and add nothing.
function piMarked(messages: unknown[]): Record<string, unknown> {
  return {
    model: "claude-sonnet-5-5",
    max_tokens: 100,
    system: [{ type: "text", text: SYSTEM, cache_control: { type: "ephemeral" } }],
    tools: [TOOLS[0], { ...TOOLS[1], cache_control: { type: "ephemeral" } }],
    messages,
  };
}

test("direct Anthropic (provider anthropic, api anthropic-messages): Pi's markers are kept and none are added", async () => {
  const { fire } = load();
  const { ctx, notes } = fakeCtx("anthropic-messages", "claude-sonnet-5-5", "anthropic");
  const payload = piMarked([{ role: "user", content: [{ type: "text", text: "hello", cache_control: { type: "ephemeral" } }] }]);
  assert.equal(await fire("before_provider_request", { payload }, ctx), undefined);
  assert.equal(countMarkers(payload), 3);
  assert.equal(notes.length, 0);
});

test("direct Anthropic: a missing rolling marker is added once, on the last user message, after Pi's trailing effort message", async () => {
  const { fire } = load();
  const { ctx } = fakeCtx("anthropic-messages", "claude-sonnet-5-5", "anthropic");
  const payload = piMarked([
    { role: "user", content: "hello" },
    REPLY,
    { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "output" }] },
    { role: "system", content: [], output_config: { effort: "high" } },
  ]);
  const out = (await fire("before_provider_request", { payload }, ctx)) as Record<string, unknown>;
  assert.equal(countMarkers(out), 3, "the rolling marker is the only one added");
  assert.equal(countMarkers(payload), 2, "the input payload is not mutated");
  const user = (out.messages as Array<{ content: Array<Record<string, unknown>> }>)[2];
  assert.deepEqual(user.content[user.content.length - 1].cache_control, { type: "ephemeral" });
  assert.equal(await fire("before_provider_request", { payload: out }, ctx), undefined);
});

test("session_compact resets the previous fingerprint so switching models after compaction does not warn with stale tokens", async () => {
  const { api, fire } = fakePi();
  extension(api as unknown as ExtensionAPI);

  const ctxBefore = fakeCtx("google-generative-ai", "gemini-4-hydrogen", "gemini-enterprise-direct");
  const bigBefore = {
    model: "gemini-4-hydrogen",
    system: "s".repeat(12000),
    contents: [{ role: "user", parts: [{ text: "x".repeat(400_000) }] }],
  };
  await fire("before_provider_request", { payload: bigBefore }, ctxBefore.ctx);

  // Compaction rewrites the conversation into a small summary, then user switches to gemini-4-neon.
  await fire("session_compact", {}, ctxBefore.ctx);

  const ctxAfter = fakeCtx("google-generative-ai", "gemini-4-neon", "gemini-enterprise-direct");
  const smallAfter = {
    model: "gemini-4-neon",
    system: "s".repeat(12000),
    contents: [{ role: "user", parts: [{ text: "compacted summary + next prompt" }] }],
  };
  await fire("before_provider_request", { payload: smallAfter }, ctxAfter.ctx);
  assert.equal(
    ctxAfter.notes.filter((n) => n.type === "warning").length,
    0,
    "no stale pre-compaction cache-bust warning after session_compact",
  );
});

test("the reprocessed count is scaled by the last request's real token total over its estimate (spidair#24)", async () => {
  const { fire } = load();
  const first = fakeCtx();
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY]) }, first.ctx);
  await fire("before_provider_request", { payload: anthropicReq([USER, REPLY], { system: SYSTEM + "!" }) }, first.ctx);
  const unscaled = Number(first.notes[0].message.match(/About (\d+) tokens/)?.[1]);
  assert.ok(unscaled > 1000);

  const { fire: fire2 } = load();
  const second = fakeCtx();
  await fire2("before_provider_request", { payload: anthropicReq([USER, REPLY]) }, second.ctx);
  // The API counted a quarter of the estimate for that request.
  await fire2("message_end", usageMessage(10, Math.round(unscaled / 4), 0), second.ctx);
  await fire2("before_provider_request", { payload: anthropicReq([USER, REPLY], { system: SYSTEM + "!" }) }, second.ctx);
  const scaled = Number(second.notes[0].message.match(/About (\d+) tokens/)?.[1]);
  assert.ok(scaled < unscaled * 0.5, `${scaled} vs ${unscaled}`);
});
