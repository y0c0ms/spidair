// D2 (docs/CACHE-BUSTS.md): thinking blocks dropped or re-signed between turns must never rewrite the cached prefix.
// thinking-guard has no before_provider_request hook: it only counts streamed thinking and steers on loops or on a
// thinking-only length stop. So the payload is built by pi-ai's real anthropic builder, and the guard's own events are fired
// for the newest assistant turn between request N and request N+1. The check is that every message of request N, except
// its trailing effort marker, is identical in request N+1.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { AssistantMessage, Message, Model, Tool } from "@earendil-works/pi-ai";
import { stream } from "@earendil-works/pi-ai/api/anthropic-messages";
import { findBust, fingerprint } from "../cache-control/prefix.ts";
import { install, STEER_TEXT } from "./index.ts";

// Claude Opus 5.5, from pi-ai's anthropic catalog (providers/data/anthropic.json).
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

const SYSTEM = "You are a coding agent. ".repeat(400);
const toolDecl = (name: string): Tool => ({ name, description: `${name} tool`, parameters: { type: "object", properties: {} } as Tool["parameters"] });

const head: Message = { role: "system", content: SYSTEM, toolsAdded: [toolDecl("read"), toolDecl("bash")], timestamp: 0 };
const user = (text: string, timestamp: number): Message => ({ role: "user", content: [{ type: "text", text }], timestamp });

// Long thinking (about 2,400 tokens each), so a change to an older turn is above findBust's tail tolerance.
const reasoning = (label: string, n: number): string => `${label} reasoning ${n}. `.repeat(400);

// Signed thinking carries a signature. Unsigned thinking has an empty signature, as after an aborted stream.
function assistant(content: AssistantMessage["content"], timestamp: number, stopReason: AssistantMessage["stopReason"] = "stop"): AssistantMessage {
  return {
    role: "assistant",
    content,
    api: CLAUDE_5.api,
    provider: CLAUDE_5.provider,
    model: CLAUDE_5.id,
    usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
    stopReason,
    timestamp,
  };
}

const signedTurn = (n: number): AssistantMessage =>
  assistant(
    [
      { type: "thinking", thinking: reasoning("Signed", n), thinkingSignature: `sig-${n}` },
      { type: "text", text: `Answer ${n}.` },
    ],
    n,
  );
const unsignedTurn = (n: number): AssistantMessage =>
  assistant(
    [
      { type: "thinking", thinking: reasoning("Unsigned", n), thinkingSignature: "" },
      { type: "text", text: `Answer ${n}.` },
    ],
    n,
  );

// Pi's real request. onPayload takes the built params and stops before any network call.
async function buildPayload(messages: Message[]): Promise<Record<string, unknown>> {
  let payload: Record<string, unknown> | undefined;
  const response = stream(CLAUDE_5, { messages }, {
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

interface GuardHarness {
  handlers: Map<string, ((event: unknown, ctx: unknown) => unknown)[]>;
  sent: string[];
  fire(name: string, event: unknown): Promise<void>;
}

// A fake of the Pi API surface thinking-guard uses. Handlers run in registration order, as Pi runs them.
function guard(): GuardHarness {
  const handlers = new Map<string, ((event: unknown, ctx: unknown) => unknown)[]>();
  const sent: string[] = [];
  const api = {
    on(name: string, fn: (event: unknown, ctx: unknown) => unknown) {
      handlers.set(name, [...(handlers.get(name) ?? []), fn]);
    },
    events: { on() {}, emit() {} },
    registerCommand() {},
    sendUserMessage(text: string) {
      sent.push(text);
    },
  };
  install(api as unknown as ExtensionAPI, () => 0);
  const ctx = { abort() {}, ui: { notify() {} } };
  return {
    handlers,
    sent,
    async fire(name, event) {
      for (const fn of handlers.get(name) ?? []) await fn(event, ctx);
    },
  };
}

// The guard's events for one streamed assistant turn: message_start, the thinking deltas, thinking_end, message_end.
async function streamTurn(g: GuardHarness, message: AssistantMessage): Promise<void> {
  await g.fire("message_start", { message });
  for (const block of message.content) {
    if (block.type !== "thinking") continue;
    await g.fire("message_update", { message, assistantMessageEvent: { type: "thinking_delta", delta: block.thinking } });
    await g.fire("message_update", { message, assistantMessageEvent: { type: "thinking_end" } });
  }
  await g.fire("message_end", { message });
}

// Request N, then the guard streams the newest turn and Pi builds request N+1 with that turn and the next prompt.
async function twoRequests(transcript: Message[], next: Message[], newest: AssistantMessage, g: GuardHarness) {
  const before = await buildPayload(transcript);
  const snapshot = JSON.stringify(transcript);
  await streamTurn(g, newest);
  assert.equal(JSON.stringify(transcript), snapshot, "the guard does not change the transcript");
  const after = await buildPayload([...transcript, newest, ...next]);
  return { before, after };
}

// Pi moves its cache_control marker to the newest user message on every request. The marker is not part of the prefix
// (prefix.ts ignores it), so it is dropped before comparing.
const withoutMarkers = (value: unknown): unknown => JSON.parse(JSON.stringify(value, (k, v) => (k === "cache_control" ? undefined : v)));

// Every message of request N except its trailing effort marker must be identical in request N+1.
function assertOlderTurnsUnchanged(before: Record<string, unknown>, after: Record<string, unknown>): void {
  const older = withoutMarkers((before.messages as unknown[]).slice(0, -1));
  assert.ok((older as unknown[]).length >= 4, "the request carries the earlier turns");
  assert.deepEqual(withoutMarkers((after.messages as unknown[]).slice(0, (older as unknown[]).length)), older);
  assert.equal(findBust(fingerprint(before), fingerprint(after)), undefined, "no bust");
}

test("thinking-guard registers no before_provider_request hook, so it cannot rewrite a payload", () => {
  assert.equal(guard().handlers.has("before_provider_request"), false);
});

test("3 turns with signed and unsigned thinking: the guard's events on the newest turn leave every earlier message unchanged", async () => {
  const g = guard();
  const transcript: Message[] = [head, user("first question", 1), signedTurn(1), user("second question", 2), unsignedTurn(2), user("third question", 3)];
  const { before, after } = await twoRequests(transcript, [user("fourth question", 4)], signedTurn(3), g);

  assertOlderTurnsUnchanged(before, after);
  const messages = after.messages as { role: string; content: unknown }[];
  const blocks = JSON.stringify(messages);
  assert.ok(blocks.includes('"signature":"sig-1"'), "the signed turn keeps its signature");
  assert.ok(blocks.includes('"text":"Unsigned reasoning 2. '), "the unsigned turn is sent as plain text, the same as in request N");
  assert.deepEqual(g.sent, [], "a stop with text does not steer");
});

test("3 turns, the newest turn stops at the length limit with only thinking: the steer path leaves every earlier message unchanged", async () => {
  const g = guard();
  const transcript: Message[] = [head, user("first question", 1), unsignedTurn(1), user("second question", 2), signedTurn(2), user("third question", 3)];
  const thinkingOnly = assistant([{ type: "thinking", thinking: reasoning("Signed", 3), thinkingSignature: "sig-3" }], 3, "length");
  const before = await buildPayload(transcript);
  const snapshot = JSON.stringify(transcript);
  await streamTurn(g, thinkingOnly);
  assert.equal(JSON.stringify(transcript), snapshot, "the guard does not change the transcript");
  // The guard steers from agent_settled, after Pi's run ends. The steer is a new user message after the newest turn.
  await g.fire("agent_settled", {});
  assert.deepEqual(g.sent, [STEER_TEXT]);
  const steered = await buildPayload([...transcript, thinkingOnly, user(STEER_TEXT, 4)]);

  assertOlderTurnsUnchanged(before, steered);
});

test("control: an older turn whose signature is rewritten between requests is reported, so the check above is not silent", async () => {
  const transcript: Message[] = [head, user("first question", 1), signedTurn(1), user("second question", 2)];
  const before = await buildPayload(transcript);
  const rewritten = assistant([{ type: "thinking", thinking: reasoning("Signed", 1), thinkingSignature: "sig-1-rewritten" }, { type: "text", text: "Answer 1." }], 1);
  const resigned: Message[] = [head, user("first question", 1), rewritten, user("second question", 2), user("third question", 3)];
  const after = await buildPayload(resigned);
  const bust = findBust(fingerprint(before), fingerprint(after));
  assert.ok(bust, "a rewritten older turn is a bust");
  assert.match(bust.reason, /^message 1 of \d+ \(assistant\) changed/);
});
