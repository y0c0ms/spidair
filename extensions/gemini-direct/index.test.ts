import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Message } from "@earendil-works/pi-ai";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import geminiDirect, { contentsOf, hasDirectCore, levelOf, mapGeminiUsage, toolChoiceOf } from "./index.ts";
import cacheControl from "../cache-control/index.ts";
import { findBust, fingerprint } from "../cache-control/prefix.ts";

test("hasDirectCore returns false when ~/.gemini-direct is absent and extension no-ops cleanly", async () => {
  const dir = mkdtempSync(join(tmpdir(), "spidair-gd-absent-"));
  const prev = process.env.GEMINI_DIRECT_DIR;
  process.env.GEMINI_DIRECT_DIR = dir;
  try {
    assert.equal(hasDirectCore(dir), false);
    let registered = false;
    const fakePi = {
      registerProvider() {
        registered = true;
      },
    } as unknown as ExtensionAPI;
    await geminiDirect(fakePi);
    assert.equal(registered, false);
  } finally {
    if (prev === undefined) delete process.env.GEMINI_DIRECT_DIR;
    else process.env.GEMINI_DIRECT_DIR = prev;
    rmSync(dir, { recursive: true, force: true });
  }
});

test("levelOf and toolChoiceOf map Pi options to Gemini direct values", () => {
  assert.equal(levelOf("minimal"), "low");
  assert.equal(levelOf("low"), "low");
  assert.equal(levelOf("medium"), "medium");
  assert.equal(levelOf("high"), "high");
  assert.equal(levelOf("xhigh"), "xhigh");
  assert.equal(levelOf(undefined), undefined);

  assert.deepEqual(toolChoiceOf("auto"), { mode: "AUTO" });
  assert.deepEqual(toolChoiceOf("none"), { mode: "NONE" });
  assert.equal(toolChoiceOf(undefined), undefined);
});

test("contentsOf translates user, assistant toolCall (with thoughtSignature), and toolResult turns", () => {
  const messages = [
    { role: "user", content: "hi", timestamp: 1 },
    {
      role: "assistant",
      content: [
        { type: "text", text: "checking" },
        { type: "toolCall", id: "c1", name: "read", arguments: { path: "a.txt" }, thoughtSignature: "sig_1" },
      ],
      api: "gemini-enterprise-direct-api",
      provider: "gemini-enterprise-direct",
      model: "gemini-4-neon",
      usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
      stopReason: "toolUse",
      timestamp: 2,
    },
    {
      role: "toolResult",
      toolCallId: "c1",
      toolName: "read",
      content: [{ type: "text", text: "ok" }],
      isError: false,
      timestamp: 3,
    },
  ] as unknown as Message[];

  const out = contentsOf(messages);
  assert.equal(out.length, 3);
  assert.deepEqual(out[0], { role: "user", parts: [{ text: "hi" }] });
  assert.deepEqual(out[1], {
    role: "model",
    parts: [
      { text: "checking" },
      { functionCall: { name: "read", args: { path: "a.txt" } }, thoughtSignature: "sig_1" },
    ],
  });
  assert.deepEqual(out[2], {
    role: "user",
    parts: [{ functionResponse: { name: "read", response: { output: "ok" } } }],
  });
});

test("mapGeminiUsage subtracts cached tokens from promptTokenCount so context size is not doubled", () => {
  const u = mapGeminiUsage({ input: 422402, output: 457, cacheRead: 419422, thoughts: 100 });
  assert.equal(u.input, 2980);
  assert.equal(u.cacheRead, 419422);
  assert.equal(u.output, 557);
  assert.equal(u.reasoning, 100);
  assert.equal(u.totalTokens, 422959);
});

test("switching from Haiku at ~30% context to gemini-4-hydrogen causes exactly 1 cache bust, then 0 on subsequent turns", () => {
  const notifications: string[] = [];
  const handlers: Record<string, Array<(event: any, ctx: any) => any>> = {};
  const fakePi = {
    on(event: string, fn: (event: any, ctx: any) => any) {
      (handlers[event] ??= []).push(fn);
    },
    registerCommand() {},
    events: { emit() {} },
  } as unknown as ExtensionAPI;

  cacheControl(fakePi);
  for (const fn of handlers.session_start ?? []) fn({}, {});

  const emitRequest = (payload: unknown, model: { id: string; api: string }) => {
    const ctx = { model, ui: { notify: (msg: string) => notifications.push(msg) } };
    for (const fn of handlers.before_provider_request ?? []) fn({ payload }, ctx);
  };

  // Build ~60k tokens (~30% of 200k) of conversation history
  const bigChunk = "context ".repeat(30_000); // ~240k chars ≈ 60k tokens
  const haikuMessages: any[] = [{ role: "user", content: bigChunk }];
  const haikuModel = { id: "claude-haiku-5-5", api: "anthropic-messages" };

  // 3 Haiku turns (appending only)
  emitRequest({ model: haikuModel.id, system: "sys", tools: [{ name: "read" }], messages: [...haikuMessages] }, haikuModel);
  haikuMessages.push({ role: "assistant", content: "ok 1" }, { role: "user", content: "next 1" });
  emitRequest({ model: haikuModel.id, system: "sys", tools: [{ name: "read" }], messages: [...haikuMessages] }, haikuModel);
  haikuMessages.push({ role: "assistant", content: "ok 2" }, { role: "user", content: "next 2" });
  emitRequest({ model: haikuModel.id, system: "sys", tools: [{ name: "read" }], messages: [...haikuMessages] }, haikuModel);
  assert.equal(notifications.length, 0, "Haiku append turns should have 0 cache busts");

  // Switch to gemini-4-hydrogen with the same transcript converted to Gemini `contents`
  const hydrogenModel = { id: "gemini-4-hydrogen", api: "gemini-enterprise-direct-api" };
  const transcript: Message[] = [
    { role: "user", content: bigChunk, timestamp: 1 },
    { role: "assistant", content: [{ type: "text", text: "ok 1" }], api: "anthropic-messages", provider: "anthropic", model: haikuModel.id, usage: {} as any, stopReason: "stop", timestamp: 2 },
    { role: "user", content: "next 1", timestamp: 3 },
    { role: "assistant", content: [{ type: "text", text: "ok 2" }], api: "anthropic-messages", provider: "anthropic", model: haikuModel.id, usage: {} as any, stopReason: "stop", timestamp: 4 },
    { role: "user", content: "next 2", timestamp: 5 },
  ];

  const makeGeminiPayload = (msgs: Message[], signalObj: object) => ({
    model: "gemini-4-hydrogen-medium",
    system: "sys",
    contents: contentsOf(msgs),
    tools: [{ name: "read", description: "read file", parameters: { type: "object" } }],
    toolChoice: undefined,
    generation: { temperature: undefined, maxOutputTokens: undefined },
    signal: signalObj,
  });

  // Turn 4 (first turn after model switch): expected 1 cache bust
  const p4 = makeGeminiPayload(transcript, { aborted: false });
  emitRequest(p4, hydrogenModel);
  assert.equal(notifications.length, 1, "Switching from Haiku to Hydrogen should produce exactly 1 cache bust");

  // Turns 5, 6, 7 on Hydrogen (with tool calls, thoughtSignature, tool results, and new AbortSignals): 0 additional busts
  transcript.push(
    {
      role: "assistant",
      content: [
        { type: "thinking", thinking: "pondering" },
        { type: "text", text: "reading" },
        { type: "toolCall", id: "tc1", name: "read", arguments: { path: "a.ts" }, thoughtSignature: "sig1" },
      ],
      api: "gemini-enterprise-direct-api",
      provider: "gemini-enterprise-direct",
      model: "gemini-4-hydrogen",
      usage: {} as any,
      stopReason: "toolUse",
      timestamp: 6,
    },
    { role: "toolResult", toolCallId: "tc1", toolName: "read", content: [{ type: "text", text: "file contents" }], isError: false, timestamp: 7 },
  );
  const p5 = makeGeminiPayload(transcript, { aborted: false });
  emitRequest(p5, hydrogenModel);

  transcript.push(
    { role: "assistant", content: [{ type: "text", text: "done" }], api: "gemini-enterprise-direct-api", provider: "gemini-enterprise-direct", model: "gemini-4-hydrogen", usage: {} as any, stopReason: "stop", timestamp: 8 },
    { role: "user", content: "follow up", timestamp: 9 },
  );
  const p6 = makeGeminiPayload(transcript, { aborted: false });
  emitRequest(p6, hydrogenModel);

  assert.equal(findBust(fingerprint(p4), fingerprint(p5)), undefined);
  assert.equal(findBust(fingerprint(p5), fingerprint(p6)), undefined);
  assert.equal(notifications.length, 1, "Subsequent Hydrogen turns must not bust the cache again");

  // Verify usage stays ~30% of 1M window (no doubled totalTokens triggering compaction)
  const u = mapGeminiUsage({ input: 305_000, output: 1_200, cacheRead: 295_000, thoughts: 400 });
  assert.equal(u.totalTokens, 306_600);
  assert.ok(u.totalTokens < 1_048_576 * 0.35);
});
