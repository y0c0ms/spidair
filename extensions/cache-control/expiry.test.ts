import { test } from "node:test";
import assert from "node:assert/strict";
import { CACHE_TTL_MS, NO, question, registerExpiryPrompt, shouldAsk, ttlMs, YES } from "./expiry.ts";

test("asks only when the cache has expired and the context is large", () => {
  assert.equal(ttlMs({ PI_CACHE_RETENTION: "long" }), CACHE_TTL_MS.long);
  assert.equal(ttlMs({}), CACHE_TTL_MS.short);
  assert.ok(shouldAsk(61 * 60_000, CACHE_TTL_MS.long, 500_000));
  assert.ok(!shouldAsk(30 * 60_000, CACHE_TTL_MS.long, 500_000), "still cached");
  assert.ok(!shouldAsk(61 * 60_000, CACHE_TTL_MS.long, 10_000), "small context: a re-send is cheap");
  assert.match(question(75 * 60_000, CACHE_TTL_MS.long, 812_000), /idle 75 min, it keeps 60 min\).*~812k tokens/);
});

function harness(choice: string | undefined, minutesIdle: number) {
  const handlers: Record<string, Function> = {};
  const sent: unknown[] = [];
  let compacted = 0;
  const pi = { on: (n: string, h: Function) => (handlers[n] = h), sendUserMessage: (c: unknown) => sent.push(c) };
  const t0 = Date.parse("2026-11-25T10:00:00Z");
  registerExpiryPrompt(pi as never, { env: { PI_CACHE_RETENTION: "long" }, now: () => t0 + minutesIdle * 60_000 });
  const ctx = {
    hasUI: true,
    getContextUsage: () => ({ tokens: 300_000 }),
    sessionManager: { getBranch: () => [{ type: "message", timestamp: new Date(t0).toISOString(), message: { role: "assistant" } }] },
    ui: { select: async () => choice, notify() {} },
    compact: (o: { onComplete: () => void }) => {
      compacted++;
      o.onComplete();
    },
  };
  return { run: () => handlers.input({ text: "hello", source: "interactive" }, ctx), sent, compacted: () => compacted };
}

test("Yes compacts, then sends the same prompt; No and a fresh cache send it untouched", async () => {
  const yes = harness(YES, 90);
  assert.deepEqual(await yes.run(), { action: "handled" });
  assert.equal(yes.compacted(), 1);
  assert.deepEqual(yes.sent, ["hello"]);
  const no = harness(NO, 90);
  assert.equal(await no.run(), undefined);
  assert.equal(no.compacted(), 0);
  const fresh = harness(YES, 10);
  assert.equal(await fresh.run(), undefined, "within the hour nothing is asked");
});
