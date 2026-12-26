import { test } from "node:test";
import assert from "node:assert/strict";
import { countsFrom } from "./counts.ts";

test("no fleet, no children: all counts are zero", () => {
  assert.deepEqual(countsFrom(undefined), { total: 0, running: 0, blocked: 0 });
  assert.deepEqual(countsFrom({ fleet: { totalActive: 0, entries: [] } }), { total: 0, running: 0, blocked: 0 });
});

test("total is the active children from the fleet; a bad count is zero", () => {
  assert.deepEqual(countsFrom({ fleet: { totalActive: 3, entries: [{}, {}, {}] } }), { total: 3, running: 3, blocked: 0 });
  assert.deepEqual(countsFrom({ fleet: { totalActive: -1 } }), { total: 0, running: 0, blocked: 0 });
  assert.deepEqual(countsFrom({ fleet: { totalActive: 1.5 } }), { total: 0, running: 0, blocked: 0 });
});

test("blocked counts children that need attention in active runs, and running is the rest", () => {
  const data = {
    fleet: { totalActive: 3 },
    asyncSnapshot: {
      runs: [
        { state: "running", steps: [{ activityState: "needs_attention" }, { activityState: "active" }] },
        { state: "running", steps: [{ activityState: "active" }] },
      ],
    },
  };
  assert.deepEqual(countsFrom(data), { total: 3, running: 2, blocked: 1 });
});

test("a finished run does not count as blocked, even if a stale step says needs_attention", () => {
  const data = {
    fleet: { totalActive: 1 },
    asyncSnapshot: { runs: [{ state: "complete", steps: [{ activityState: "needs_attention" }] }] },
  };
  assert.deepEqual(countsFrom(data), { total: 1, running: 1, blocked: 0 });
});

test("blocked never exceeds total", () => {
  const data = {
    fleet: { totalActive: 1 },
    asyncSnapshot: { runs: [{ state: "queued", steps: [{ activityState: "needs_attention" }, { activityState: "needs_attention" }] }] },
  };
  assert.deepEqual(countsFrom(data), { total: 1, running: 0, blocked: 1 });
});

test("a deeply nested snapshot stops counting instead of hanging", () => {
  let node: Record<string, unknown> = { activityState: "needs_attention" };
  for (let i = 0; i < 40; i++) node = { child: node };
  const data = { fleet: { totalActive: 5 }, asyncSnapshot: { runs: [{ state: "running", steps: node }] } };
  assert.equal(countsFrom(data).blocked, 0, "beyond the depth limit nothing is counted");
});
