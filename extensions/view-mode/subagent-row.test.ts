import { test } from "node:test";
import assert from "node:assert/strict";
import { fmtDuration, fmtTokens, subagentCallRows, subagentInfo } from "./subagent-row.ts";

const plain = (rows: { text: string }[][]) => rows.map((r) => r.map((s) => s.text).join(""));

test("the header is the arrow, the agent, the model, and the first useful line of the task; ctrl+o shows it whole", () => {
  const task = "You are in an isolated git worktree. Work only there.\nFix the effort ladder default for headless runs.\nRun only its tests.";
  const [header] = subagentCallRows({ agent: "spidair-worker", model: "anthropic/claude-haiku-5-5", task }, "running", undefined);
  assert.equal(plain([header])[0], "▸ spidair-worker · haiku-5-5  Fix the effort ladder default for headless runs.  (+2 lines · ctrl+o)");
  const long = "x".repeat(400);
  assert.ok(plain([subagentCallRows({ agent: "scout", task: long }, "running", undefined)[0]])[0].endsWith("…"));
  const [full] = subagentCallRows({ agent: "scout", task: long }, "running", undefined, false, true);
  assert.equal(plain([full])[0], `▸ scout  ${long}`);
});

test("a parallel call is one header and one short line per task, also when tasks came as a JSON string", () => {
  const tasks = [{ agent: "w", model: "anthropic/claude-haiku-5-5", task: "Do A.\nmore" }, { agent: "w", model: "anthropic/claude-haiku-5-5", task: "Do B." }];
  for (const arg of [tasks, JSON.stringify(tasks)]) {
    const rows = plain(subagentCallRows({ tasks: arg }, "running", undefined));
    assert.deepEqual(rows.slice(0, 3), ["▸ 2 tasks · w · haiku-5-5", "  1. w  Do A.", "  2. w  Do B."]);
  }
});

test("a running spawn shows Running, then the async launch shows the run id", () => {
  assert.deepEqual(plain(subagentCallRows({ agent: "scout", task: "t" }, "running", undefined)), ["▸ scout  t", "└ Running"]);
  const info = subagentInfo({ details: { runId: "abc123", asyncId: "abc123" } }, { agent: "scout", task: "t", async: true });
  assert.equal(info.async, true);
  assert.deepEqual(plain(subagentCallRows({ agent: "scout", task: "t", async: true }, "ok", info)), ["▸ scout  t", "└ Running in background (ID abc123)"]);
});

test("a foreground result with progress shows Done with tools, tokens and time", () => {
  const info = subagentInfo(
    { details: { results: [{ progress: { toolCount: 7, tokens: 8200, durationMs: 19_400 } }] } },
    { agent: "scout", task: "t" },
  );
  assert.equal(info.async, false);
  assert.deepEqual(plain(subagentCallRows({ agent: "scout", task: "t" }, "ok", info)).at(-1), "└ Done · 7 tools · 8k tok · 19s");
});

test("an error shows Failed and the arrow in the error tone", () => {
  const rows = subagentCallRows({ agent: "scout", task: "t" }, "error", undefined);
  assert.equal(plain(rows).at(-1), "└ Failed");
  assert.equal(rows[0][0].tone, "error");
});

test("missing progress falls back to Done without numbers, never a made-up figure", () => {
  assert.equal(plain(subagentCallRows({ agent: "scout", task: "t" }, "ok", undefined)).at(-1), "└ Done");
});

test("formatting: tokens and durations", () => {
  assert.equal(fmtTokens(950), "950 tok");
  assert.equal(fmtTokens(8200), "8k tok");
  assert.equal(fmtTokens(1_200_000), "1.2M tok");
  assert.equal(fmtDuration(19_400), "19s");
  assert.equal(fmtDuration(125_000), "2m 5s");
});

test("the arrow takes the state colour: accent while running, success when done", () => {
  assert.equal(subagentCallRows({ agent: "a", task: "t" }, "running", undefined)[0][0].tone, "accent");
  assert.equal(subagentCallRows({ agent: "a", task: "t" }, "ok", undefined)[0][0].tone, "success");
});
