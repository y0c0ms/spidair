import { test } from "node:test";
import assert from "node:assert/strict";
import {
  STABILITY_TAIL_TOKENS,
  estimateTokens,
  findBust,
  fingerprint,
  formatReport,
  hitRate,
  type CacheStat,
  type Fingerprint,
} from "./prefix.ts";
import { addCacheMarkers, MARKER } from "./markers.ts";

// About 3000 tokens, well above the tail tolerance.
const SYSTEM = "s".repeat(12000);
const TOOLS = [
  { name: "read", description: "read a file" },
  { name: "bash", description: "run a command" },
];
const SMALL = "short message";
const USER = { role: "user", content: SMALL };
const REPLY = { role: "assistant", content: [{ type: "text", text: "ok" }] };

function req(messages: unknown[], over: Record<string, unknown> = {}): Record<string, unknown> {
  return { model: "claude-opus", max_tokens: 100, system: SYSTEM, tools: TOOLS, messages, ...over };
}

function hashes(fp: Fingerprint): string[] {
  return fp.components.map((c) => c.hash);
}

test("estimateTokens uses about four characters per token", () => {
  assert.equal(estimateTokens("abcd"), 1);
  assert.equal(estimateTokens("abcde"), 2);
  assert.equal(estimateTokens(""), 0);
});

test("a normal append is not a bust", () => {
  const prev = fingerprint(req([USER]));
  const next = fingerprint(req([USER, REPLY, { role: "user", content: "next question" }]));
  assert.equal(findBust(prev, next), undefined);
});

test("an identical request is not a bust", () => {
  const prev = fingerprint(req([USER]));
  assert.equal(findBust(prev, fingerprint(req([USER]))), undefined);
});

test("a system prompt edit is a bust and reports the reprocessed tokens", () => {
  const prev = fingerprint(req([USER, REPLY]));
  const next = fingerprint(req([USER, REPLY], { system: SYSTEM + " edited" }));
  const bust = findBust(prev, next);
  assert.ok(bust);
  assert.equal(bust.reason, "system prompt changed (first difference at char 12001 of 12002: \"\\\"\" → \" edited\\\"\")");
  // The system prompt and both messages are reprocessed.
  const expected = prev.components.slice(2).reduce((n, c) => n + c.tokens, 0);
  assert.equal(bust.reprocessedTokens, expected);
  assert.ok(bust.reprocessedTokens > STABILITY_TAIL_TOKENS);
});

test("a tool reorder is a bust", () => {
  const prev = fingerprint(req([USER]));
  const bust = findBust(prev, fingerprint(req([USER], { tools: [...TOOLS].reverse() })));
  assert.equal(bust?.reason, "tool list changed (tool order changed)");
});

test("a changed model is a bust", () => {
  const prev = fingerprint(req([USER]));
  const bust = findBust(prev, fingerprint(req([USER], { model: "other" })));
  assert.equal(bust?.reason, "request settings changed (model: \"claude-opus\" → \"other\")");
});

test("an edited earlier message is a bust that names the message", () => {
  const prev = fingerprint(req([{ role: "user", content: "y".repeat(8000) }, REPLY, USER]));
  const next = fingerprint(req([{ role: "user", content: "z".repeat(8000) }, REPLY, USER]));
  assert.equal(findBust(prev, next)?.reason, "message 0 of 3 (user) changed (first difference at char 12 of 8028: \"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\" → \"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\")");
});

test("a shorter history is a bust", () => {
  const prev = fingerprint(req([USER, REPLY, { role: "user", content: "y".repeat(8000) }]));
  const next = fingerprint(req([USER, REPLY]));
  assert.match(findBust(prev, next)?.reason ?? "", /conversation shortened at message 2 \(user\)/);
});

test("a change within the tail tolerance is not reported", () => {
  const prev = fingerprint(req([USER, REPLY, { role: "user", content: SMALL }]));
  const next = fingerprint(req([USER, REPLY, { role: "user", content: "different but small" }]));
  assert.equal(findBust(prev, next), undefined);
});

test("cache_control markers do not change the fingerprint", () => {
  // Pi sends block-shaped system and messages. Markers only add cache_control keys to them.
  const blocks = req([{ role: "user", content: [{ type: "text", text: SMALL }] }, REPLY], {
    system: [{ type: "text", text: SYSTEM }],
  });
  const marked = addCacheMarkers(blocks, { maxBreakpoints: 4, markTools: true }).payload;
  assert.notEqual(JSON.stringify(blocks), JSON.stringify(marked));
  assert.equal(findBust(fingerprint(blocks), fingerprint(marked)), undefined);
  assert.deepEqual(hashes(fingerprint(blocks)), hashes(fingerprint(marked)));
  assert.equal(MARKER.type, "ephemeral");
});

test("key order does not change the fingerprint", () => {
  const a = req([USER]);
  const b = { messages: [USER], tools: TOOLS, system: SYSTEM, model: "claude-opus", max_tokens: 100 };
  assert.deepEqual(hashes(fingerprint(a)), hashes(fingerprint(b)));
});

test("hit rate counts cache reads over all input tokens", () => {
  assert.equal(hitRate({ input: 100, cacheRead: 900, cacheWrite: 0 }), 90);
  assert.equal(hitRate({ input: 50, cacheRead: 150, cacheWrite: 100 }), 50);
  assert.equal(hitRate({ input: 200, cacheRead: 0, cacheWrite: 800 }), 0);
  assert.equal(hitRate({ input: 0, cacheRead: 0, cacheWrite: 0 }), null);
});

test("the report shows the empty state", () => {
  assert.match(formatReport([], { requests: 0, busts: 0 }), /no requests/);
});

test("the report shows hit rate, totals and busts", () => {
  const stats: CacheStat[] = [
    { seq: 1, model: "claude-opus", input: 100, cacheRead: 900, cacheWrite: 0, hitPct: 90 },
    {
      seq: 2,
      model: "claude-opus",
      input: 0,
      cacheRead: 0,
      cacheWrite: 1000,
      hitPct: 0,
      bust: { reason: "system prompt changed", reprocessedTokens: 3000 },
    },
  ];
  const text = formatReport(stats, { requests: 7, busts: 1 });
  assert.match(text, /last 2 requests, hit rate 45\.0%/);
  assert.match(text, /Total 7 requests, 1 busts/);
  assert.match(text, /#1 claude-opus  hit 90\.0%/);
  assert.match(text, /#2 claude-opus  hit 0\.0%.*BUST: system prompt changed \(about 3000 tokens reprocessed\)/);
});

test("a thinking or effort change is not a bust, a model change is", () => {
  const big = Array.from({ length: 40 }, (_, i) => ({ role: "user", content: `message ${i} ${"x".repeat(400)}` }));
  const base = { model: "claude-haiku-5-5", max_tokens: 8000, system: [{ type: "text", text: "sys" }], tools: [], messages: big };
  const low = { ...base, thinking: { type: "adaptive" }, output_config: { effort: "low" } };
  const high = { ...base, thinking: { type: "adaptive" }, output_config: { effort: "high" } };
  const otherModel = { ...high, model: "claude-opus-5" };
  assert.equal(findBust(fingerprint(low), fingerprint(high)), undefined, "effort change keeps the cache");
  assert.ok(findBust(fingerprint(high), fingerprint(otherModel)), "model change still busts");
});

test("a payload that keeps its conversation in `contents` is not a settings bust when it grows", () => {
  const turn = (i: number) => ({ role: "user", parts: [{ text: `message ${i} ${"x".repeat(400)}` }] });
  const base = { model: "gemini-4-neon", system: "sys", tools: [], signal: {} };
  const a = { ...base, contents: Array.from({ length: 40 }, (_, i) => turn(i)) };
  const b = { ...base, signal: { other: 1 }, contents: Array.from({ length: 42 }, (_, i) => turn(i)) };
  assert.equal(findBust(fingerprint(a), fingerprint(b)), undefined);
});

test("max_tokens and sampling settings never count as a bust: they are not part of the cached prefix", () => {
  const base = { model: "claude-opus", tools: [{ name: "read" }], system: "s".repeat(12000), messages: [{ role: "user", content: "x".repeat(12000) }] };
  const a = fingerprint({ ...base, max_tokens: 64000, temperature: 1 });
  const b = fingerprint({ ...base, max_tokens: 63380, temperature: 0.7, stream: true });
  assert.equal(findBust(a, b), undefined);
  assert.ok(findBust(a, fingerprint({ ...base, model: "other", max_tokens: 64000 })), "the model still counts");
});

test("the last user message as one text block and the same message as a plain string are not a bust", () => {
  // Pi sends the last user message as a text block carrying cache_control. Once it is no longer last it is a string.
  const text = "X".repeat(20000);
  const prev = fingerprint(req([{ role: "user", content: [{ type: "text", text, cache_control: { type: "ephemeral" } }] }]));
  const next = fingerprint(req([{ role: "user", content: text }, REPLY, { role: "user", content: "next question" }]));
  assert.equal(findBust(prev, next), undefined);
  assert.equal(findBust(next, prev), undefined);
});

test("a changed text in a single-block message is still a bust", () => {
  const prev = fingerprint(req([{ role: "user", content: [{ type: "text", text: "X".repeat(20000), cache_control: { type: "ephemeral" } }] }]));
  const next = fingerprint(req([{ role: "user", content: "Y".repeat(20000) }, REPLY, { role: "user", content: "next question" }]));
  assert.match(findBust(prev, next)?.reason ?? "", /^message 0 of 1 \(user\) changed \(first difference at char 12 /);
});

test("multi-block content, images and tool results do not normalize to a string", () => {
  const message = (content: unknown) => fingerprint(req([{ role: "user", content }, REPLY, USER]));
  const plain = message("ab");
  assert.notEqual(hashes(message([{ type: "text", text: "a" }, { type: "text", text: "b" }]))[3], hashes(plain)[3]);
  assert.notEqual(hashes(message([{ type: "image", source: { type: "base64", media_type: "image/png", data: "ab" } }]))[3], hashes(message("ab"))[3]);
  assert.notEqual(hashes(message([{ type: "tool_result", tool_use_id: "t1", content: "ab" }]))[3], hashes(plain)[3]);
});
