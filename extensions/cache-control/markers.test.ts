import { test } from "node:test";
import assert from "node:assert/strict";
import { addCacheMarkers, countMarkers, isObj, MARKER } from "./markers.ts";

const BIG = "x".repeat(8000);
const OPTS = { maxBreakpoints: 4, markTools: true };

// Reads a nested field. Returns undefined when the path does not exist.
function at(value: unknown, ...path: Array<string | number>): unknown {
  let v = value;
  for (const k of path) {
    if (Array.isArray(v) && typeof k === "number") v = v[k];
    else if (isObj(v) && typeof k === "string") v = v[k];
    else return undefined;
  }
  return v;
}

// Anthropic-shaped request with no markers.
function request(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    model: "claude-opus",
    max_tokens: 1024,
    system: BIG,
    tools: [
      { name: "read", input_schema: { type: "object" } },
      { name: "bash", input_schema: { type: "object" } },
    ],
    messages: [
      { role: "user", content: "first question" },
      { role: "assistant", content: [{ type: "text", text: "answer" }] },
      { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "output" }] },
    ],
    ...over,
  };
}

test("a bare request gets three markers: rolling message, system and last tool", () => {
  const r = addCacheMarkers(request(), OPTS);
  assert.equal(r.added, 3);
  assert.equal(countMarkers(r.payload), 3);
  assert.deepEqual(at(r.payload, "system"), [{ type: "text", text: BIG, cache_control: MARKER }]);
  assert.equal(at(r.payload, "tools", 0, "cache_control"), undefined);
  assert.deepEqual(at(r.payload, "tools", 1, "cache_control"), MARKER);
  assert.deepEqual(at(r.payload, "messages", 2, "content", 0, "cache_control"), MARKER);
  assert.equal(at(r.payload, "messages", 0, "content"), "first question");
});

test("markers are added once: a second pass over the output adds nothing", () => {
  const once = addCacheMarkers(request(), OPTS).payload;
  const twice = addCacheMarkers(once, OPTS);
  assert.equal(twice.added, 0);
  assert.equal(twice.payload, once);
  assert.equal(countMarkers(twice.payload), 3);
});

test("markers Pi already set are not duplicated, only the missing ones are added", () => {
  const piMarked = request({
    system: [{ type: "text", text: BIG, cache_control: MARKER }],
    messages: [
      { role: "user", content: "first question" },
      { role: "assistant", content: [{ type: "text", text: "answer" }] },
      { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "output", cache_control: MARKER }] },
    ],
  });
  const r = addCacheMarkers(piMarked, OPTS);
  assert.equal(r.added, 1);
  assert.equal(countMarkers(r.payload), 3);
  assert.deepEqual(at(r.payload, "tools", 1, "cache_control"), MARKER);
  assert.equal(at(r.payload, "system", 0, "cache_control"), MARKER);
  assert.equal(Array.isArray(at(r.payload, "system")) && (at(r.payload, "system") as unknown[]).length, 1);
});

test("the total never exceeds 4, counting markers already in the payload", () => {
  const full = request({
    system: [{ type: "text", text: BIG, cache_control: MARKER }],
    tools: [
      { name: "read", cache_control: MARKER },
      { name: "bash" },
    ],
    messages: [
      { role: "user", content: "first question" },
      { role: "assistant", content: [{ type: "text", text: "answer", cache_control: MARKER }] },
      { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "output", cache_control: MARKER }] },
    ],
  });
  // Four markers already: system, tools[0], assistant text and the last user message.
  assert.equal(countMarkers(full), 4);
  const r = addCacheMarkers(full, OPTS);
  assert.equal(r.added, 0);
  assert.equal(r.payload, full);
  assert.equal(countMarkers(r.payload), 4);
});

test("with three markers already present, exactly one more is added", () => {
  const p = request({
    system: [{ type: "text", text: BIG, cache_control: MARKER }],
    messages: [
      { role: "user", content: "first question" },
      { role: "assistant", content: [{ type: "text", text: "answer", cache_control: MARKER }] },
      { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "output", cache_control: MARKER }] },
    ],
  });
  const r = addCacheMarkers(p, OPTS);
  assert.equal(r.added, 1);
  assert.equal(countMarkers(r.payload), 4);
  assert.equal(at(r.payload, "tools", 1, "cache_control") !== undefined, true);
});

test("maxBreakpoints lowers the cap and keeps the rolling marker first", () => {
  const r = addCacheMarkers(request(), { maxBreakpoints: 2, markTools: true });
  assert.equal(r.added, 2);
  assert.equal(countMarkers(r.payload), 2);
  assert.deepEqual(at(r.payload, "messages", 2, "content", 0, "cache_control"), MARKER);
  assert.deepEqual(at(r.payload, "system", 0, "cache_control"), MARKER);
  assert.equal(at(r.payload, "tools", 1, "cache_control"), undefined);
});

test("maxBreakpoints 0 adds nothing, and values above 4 are capped at 4", () => {
  assert.equal(addCacheMarkers(request(), { maxBreakpoints: 0, markTools: true }).added, 0);
  const r = addCacheMarkers(request(), { maxBreakpoints: 9, markTools: true });
  assert.equal(countMarkers(r.payload), 3);
});

test("markTools false leaves tool definitions untouched", () => {
  const r = addCacheMarkers(request(), { maxBreakpoints: 4, markTools: false });
  assert.equal(r.added, 2);
  assert.equal(at(r.payload, "tools", 1, "cache_control"), undefined);
});

test("a string user message becomes a marked text block", () => {
  const p = request({ messages: [{ role: "user", content: "hello there" }] });
  const r = addCacheMarkers(p, { maxBreakpoints: 1, markTools: false });
  assert.deepEqual(at(r.payload, "messages", 0, "content"), [
    { type: "text", text: "hello there", cache_control: MARKER },
  ]);
});

test("the input payload is never mutated", () => {
  const p = request();
  const before = JSON.stringify(p);
  addCacheMarkers(p, OPTS);
  assert.equal(JSON.stringify(p), before);
});

test("a last user message with no markable block gets no rolling marker, the system prompt still does", () => {
  const p = request({ messages: [{ role: "user", content: [{ type: "tool_use", id: "x", name: "y", input: {} }] }] });
  const r = addCacheMarkers(p, { maxBreakpoints: 4, markTools: false });
  assert.equal(r.added, 1);
  assert.equal(at(r.payload, "messages", 0, "content", 0, "cache_control"), undefined);
  assert.deepEqual(at(r.payload, "system", 0, "cache_control"), MARKER);
});

test("an OpenAI-shaped payload without system or tools still gets the rolling marker", () => {
  const p = { model: "local", messages: [{ role: "user", content: [{ type: "text", text: "hi" }] }] };
  const r = addCacheMarkers(p, OPTS);
  assert.equal(r.added, 1);
  assert.equal(countMarkers(r.payload), 1);
});

test("a non-object payload is returned unchanged", () => {
  assert.deepEqual(addCacheMarkers("text", OPTS), { payload: "text", added: 0 });
});

test("markers copy Pi's ttl: with a 1h marker in the messages, tools and system get 1h too (Anthropic: no 1h after 5m)", async () => {
  const { addCacheMarkers } = await import("./markers.ts");
  const payload = {
    tools: [{ name: "a", input_schema: {} }],
    system: [{ type: "text", text: "sys" }],
    messages: [
      { role: "user", content: [{ type: "text", text: "q", cache_control: { type: "ephemeral", ttl: "1h" } }] },
      { role: "assistant", content: [{ type: "text", text: "a" }] },
      { role: "user", content: [{ type: "text", text: "q2" }] },
    ],
  };
  const out = addCacheMarkers(payload, { maxBreakpoints: 4, markTools: true }).payload as typeof payload;
  // In Anthropic's order (tools, system, messages) every marker after a 1h one must also be 1h.
  const ttls: string[] = [];
  const walk = (v: unknown): void => {
    if (Array.isArray(v)) return v.forEach(walk);
    if (v && typeof v === "object") {
      const o = v as Record<string, unknown>;
      if (o.cache_control) ttls.push(((o.cache_control as { ttl?: string }).ttl ?? "5m"));
      Object.entries(o).forEach(([k, x]) => k !== "cache_control" && walk(x));
    }
  };
  walk(out.tools);
  walk(out.system);
  walk(out.messages);
  assert.ok(ttls.length >= 3, ttls.join(","));
  assert.ok(ttls.every((t) => t === "1h"), ttls.join(","));
  // No ttl in the payload: plain 5-minute markers as before.
  const plain = addCacheMarkers({ ...payload, messages: [{ role: "user", content: [{ type: "text", text: "q" }] }] }, { maxBreakpoints: 4, markTools: true }).payload;
  assert.ok(!JSON.stringify(plain).includes('"ttl"'));
});
