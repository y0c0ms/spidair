import { test } from "node:test";
import assert from "node:assert/strict";
import { formatTreeCounts, treeCounts } from "./tree.ts";

// A manager (level 0) with three leads (level 1), and eight workers (level 2) spread over them.
function threeLevelSnapshot(): unknown {
  const worker = (state: string) => ({ state, agent: "spidair-worker" });
  const lead = (states: string[]) => ({ state: "running", agent: "spidair-lead", steps: states.map(worker) });
  return {
    runs: [
      {
        state: "running",
        agent: "spidair-manager",
        children: [lead(["running", "running", "complete"]), lead(["running", "queued", "complete"]), lead(["complete", "complete"])],
      },
    ],
  };
}

test("a three-level tree counts each level", () => {
  const c = treeCounts(threeLevelSnapshot());
  assert.deepEqual(c.levels.map((l) => [l.level, l.total]), [[0, 1], [1, 3], [2, 8]]);
  assert.equal(c.total, 12);
});

test("active counts the queued and running nodes per level", () => {
  const c = treeCounts(threeLevelSnapshot());
  assert.deepEqual(c.levels.map((l) => l.active), [1, 3, 4]);
  assert.equal(c.active, 8);
});

test("the line the command shows", () => {
  assert.equal(
    formatTreeCounts(treeCounts(threeLevelSnapshot())),
    "level 0: 1  level 1: 3  level 2: 8   total 12 (active 8)",
  );
});

test("no runs, a missing snapshot, or a malformed one counts nothing", () => {
  assert.deepEqual(treeCounts(undefined), { levels: [], total: 0, active: 0 });
  assert.deepEqual(treeCounts({ runs: [] }), { levels: [], total: 0, active: 0 });
  assert.deepEqual(treeCounts({ runs: [null, 3, "x"] }), { levels: [], total: 0, active: 0 });
  assert.equal(formatTreeCounts(treeCounts(undefined)), "no sub agents in this session");
});

test("a single top-level run is level 0 alone", () => {
  assert.deepEqual(treeCounts({ runs: [{ state: "complete" }] }).levels, [{ level: 0, total: 1, active: 0 }]);
});

test("steps and children are both direct children of the node above them", () => {
  const c = treeCounts({ runs: [{ state: "running", steps: [{ state: "running" }], children: [{ status: "pending" }] }] });
  assert.deepEqual(c.levels.map((l) => [l.level, l.total, l.active]), [[0, 1, 1], [1, 2, 2]]);
});

test("a cycle-free but very deep tree stops at the level limit instead of recursing forever", () => {
  let node: Record<string, unknown> = { state: "running" };
  for (let i = 0; i < 40; i++) node = { state: "running", children: [node] };
  const c = treeCounts({ runs: [node] });
  assert.equal(c.levels.length, 16);
});
