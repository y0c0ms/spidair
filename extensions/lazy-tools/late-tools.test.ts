// B2 (docs/CACHE-BUSTS.md): a package tool that registers after the session started.
// Each request is built by pi-ai's real anthropic builder (api/anthropic-messages.js), so the tools, the placeholder and
// the tool_addition blocks are what Pi sends. The registration is the transcript delta Pi's agent loop writes before the
// next request (agent-loop.js declareToolChanges: a system message with toolsAdded, placed before the new user message).
import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { AssistantMessage, Message, Model, Tool } from "@earendil-works/pi-ai";
import { stream } from "@earendil-works/pi-ai/api/anthropic-messages";
import { findBust, fingerprint, STABILITY_TAIL_TOKENS } from "../cache-control/prefix.ts";
import { install } from "./index.ts";

// Claude Opus 5.5, from pi-ai's anthropic catalog (providers/data/anthropic.json): native mid-conversation tool changes.
const CLAUDE_5: Model<"anthropic-messages"> = {
  id: "claude-opus-5-5",
  name: "Claude Opus 5.5",
  api: "anthropic-messages",
  provider: "anthropic",
  baseUrl: "https://api.anthropic.com",
  reasoning: true,
  input: ["text", "image"],
  cost: { input: 4, output: 20, cacheRead: 0.2, cacheWrite: 5 },
  contextWindow: 1000000,
  maxTokens: 128000,
  thinkingLevelMap: { minimal: null, low: "low", medium: "medium", high: "high", xhigh: "xhigh", max: "max", off: null },
  compat: {
    forceAdaptiveThinking: true,
    supportsTemperature: false,
    supportsMidConvoEffort: true,
    supportsMidConvoSystemMessages: true,
    supportsMidConvoToolChanges: true,
    supportsStrictTools: true,
  },
  promptCache: { short: 300, long: 3600 },
};

// Claude Haiku 4.5, from the same catalog: no mid-conversation tool changes, so Pi declares the whole tool list.
const CLAUDE_4: Model<"anthropic-messages"> = {
  id: "claude-haiku-4-5",
  name: "Claude Haiku 4.5",
  api: "anthropic-messages",
  provider: "anthropic",
  baseUrl: "https://api.anthropic.com",
  reasoning: true,
  input: ["text", "image"],
  cost: { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 },
  contextWindow: 200000,
  maxTokens: 64000,
  compat: { supportsStrictTools: true },
  promptCache: { short: 300, long: 3600 },
};

const SYSTEM = "You are a coding agent. ".repeat(400);
// About 4,500 tokens: a bust that reprocesses it is above the tail tolerance.
const LONG_PROMPT = "The cache must keep its prefix unchanged. ".repeat(600);
const BASE_TOOLS = ["read", "bash", "edit", "write"];

const toolDecl = (name: string): Tool => ({ name, description: `${name} tool`, parameters: { type: "object", properties: {} } as Tool["parameters"] });

const transcriptHead = (names: string[]): Message => ({ role: "system", content: SYSTEM, toolsAdded: names.map(toolDecl), timestamp: 0 });
// What Pi's agent loop writes when a tool registers between two requests.
const toolRegistered = (name: string): Message => ({ role: "system", content: "", toolsAdded: [toolDecl(name)], timestamp: 2 });
// Block form, so the prompt goes out in the same shape before and after it stops being the last message. A plain string
// prompt flips shape (Pi marks the last user message as a block), which the fingerprint reports even without a tool change;
// the characterization test at the end of this file shows that case.
const user = (text: string, timestamp: number): Message => ({ role: "user", content: [{ type: "text", text }], timestamp });
const userString = (text: string, timestamp: number): Message => ({ role: "user", content: text, timestamp });
const reply = (model: Model<"anthropic-messages">, text: string, timestamp: number): AssistantMessage => ({
  role: "assistant",
  content: [{ type: "text", text }],
  api: model.api,
  provider: model.provider,
  model: model.id,
  usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
  stopReason: "stop",
  timestamp,
});

// Pi's real request for these messages. onPayload takes the built params and stops before any network call.
async function buildPayload(model: Model<"anthropic-messages">, messages: Message[]): Promise<Record<string, unknown>> {
  let payload: Record<string, unknown> | undefined;
  const response = stream(model, { messages }, {
    apiKey: "test-key",
    onPayload(built) {
      payload = built as Record<string, unknown>;
      throw new Error("payload captured");
    },
  });
  await response.result();
  assert.ok(payload, "pi-ai built a request payload");
  return payload;
}

// The lazy-tools before_provider_request hook, as Pi runs it: a returned payload replaces the request, undefined keeps it.
function providerHook(): (payload: Record<string, unknown>) => Record<string, unknown> | undefined {
  const hooks: ((event: { payload: unknown }, ctx: unknown) => unknown)[] = [];
  const api = {
    on(name: string, fn: (event: { payload: unknown }, ctx: unknown) => unknown) {
      if (name === "before_provider_request") hooks.push(fn);
    },
    getActiveTools: () => [],
    getAllTools: () => [],
    setActiveTools() {},
    registerTool() {},
    appendEntry() {},
  };
  install(api as unknown as ExtensionAPI, {});
  return (payload) => {
    for (const hook of hooks) {
      const out = hook({ payload }, {});
      if (out !== undefined) return out as Record<string, unknown>;
    }
    return undefined;
  };
}

const toolNames = (payload: Record<string, unknown>): string[] =>
  (payload.tools as { name: string }[]).map((t) => t.name);

const messagesJson = (payload: Record<string, unknown>): string => JSON.stringify(payload.messages);

// Request N: the session so far. Request N+1: after one reply, then a tool registers, then the next prompt.
async function twoRequests(model: Model<"anthropic-messages">, late: string, prompt = user, afterSystem = SYSTEM) {
  const before = await buildPayload(model, [transcriptHead(BASE_TOOLS), prompt(LONG_PROMPT, 1)]);
  const after = await buildPayload(model, [
    { ...transcriptHead(BASE_TOOLS), content: afterSystem },
    prompt(LONG_PROMPT, 1),
    reply(model, "Looked at it.", 1),
    toolRegistered(late),
    user("Next step?", 3),
  ]);
  return { before, after };
}

test("Claude 5.x: a tool that registers between two requests is declared as a tool_addition, and the cached prefix is unchanged", async () => {
  const hook = providerHook();
  for (const late of ["mcp__docs__search", "web_search"]) {
    const { before, after } = await twoRequests(CLAUDE_5, late);
    assert.deepEqual(toolNames(before), [...BASE_TOOLS, "__pi_deferred_placeholder__"], `${late}: first request declares the placeholder`);
    assert.deepEqual(toolNames(after), toolNames(before), `${late}: the tools array is not rewritten`);
    assert.match(messagesJson(after), new RegExp(`"tool_addition".*"name":"${late}"`), `${late}: declared as a tool_addition message`);
    assert.equal(hook(after), undefined, `${late}: lazy-tools leaves the native payload alone`);
    assert.equal(findBust(fingerprint(before), fingerprint(after)), undefined, `${late}: no bust`);
  }
});

test("control: the same two requests with a changed system prompt do bust, so the detector is not silent", async () => {
  const { before, after } = await twoRequests(CLAUDE_5, "mcp__docs__search", user, `${SYSTEM}Changed.`);
  const bust = findBust(fingerprint(before), fingerprint(after));
  assert.ok(bust, "a changed system prompt is reported");
  assert.match(bust.reason, /system prompt changed/);
});

// Was a characterization of a detector false alarm (the last user message as one marked text block in request N, a plain
// string in N+1). Fixed in cache-control (docs/CACHE-BUSTS.md E4), so the same turns now read as a normal append.
test("a plain-string prompt that was last in request N is not a bust in N+1, with or without a late tool", async () => {
  const head = transcriptHead(BASE_TOOLS);
  const before = await buildPayload(CLAUDE_5, [head, userString(LONG_PROMPT, 1)]);
  const normalTurn = await buildPayload(CLAUDE_5, [head, userString(LONG_PROMPT, 1), reply(CLAUDE_5, "Looked at it.", 1), user("Next step?", 3)]);
  const lateTurn = await buildPayload(CLAUDE_5, [
    head,
    userString(LONG_PROMPT, 1),
    reply(CLAUDE_5, "Looked at it.", 1),
    toolRegistered("mcp__docs__search"),
    user("Next step?", 3),
  ]);
  assert.equal(findBust(fingerprint(before), fingerprint(normalTurn)), undefined, "a normal turn is an append");
  assert.equal(findBust(fingerprint(before), fingerprint(lateTurn)), undefined, "a late tool on Claude 5.x adds no bust");
});

test("model without native tool changes: a late tool that lazy-tools keeps out of the payload is not a bust", async () => {
  const hook = providerHook();
  for (const late of ["mcp__docs__search", "web_search"]) {
    const { before, after } = await twoRequests(CLAUDE_4, late);
    assert.deepEqual(toolNames(before), BASE_TOOLS, `${late}: the first request declares the base tools`);
    assert.deepEqual(toolNames(after), [...BASE_TOOLS, late], `${late}: Pi declares the late tool in the tools array`);
    const filtered = hook(after) ?? after;
    assert.deepEqual(toolNames(filtered), BASE_TOOLS, `${late}: lazy-tools filters the dormant tool out`);
    assert.equal(findBust(fingerprint(before), fingerprint(filtered)), undefined, `${late}: no bust after the filter`);
  }
});

test("model without native tool changes: a late tool outside the dormant list is declared, so the next request is a bust", async () => {
  const hook = providerHook();
  const { before, after } = await twoRequests(CLAUDE_4, "docs_lookup");
  assert.equal(hook(after), undefined, "lazy-tools has no rule for docs_lookup, so the payload is unchanged");
  const bust = findBust(fingerprint(before), fingerprint(after));
  assert.ok(bust, "a tools array that grows reprocesses the whole prompt");
  assert.equal(bust.reason, "tool list changed (added docs_lookup)");
  assert.ok(bust.reprocessedTokens > STABILITY_TAIL_TOKENS);
});
