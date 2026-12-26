import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { Theme } from "@earendil-works/pi-coding-agent";
import { visibleWidth } from "@earendil-works/pi-tui";
import { newScanCache } from "../swarm-watch/model.ts";
import { buildForest, type RunInfo } from "../swarm-watch/model.ts";
import { DEFAULT_LAYOUT, scanRailNodes, type RailState } from "./model.ts";
import { SwarmRailComponent, stateMark, treeRowCells, TIMER_COL, TOKENS_COL } from "./rail.ts";
import { MIN, NOW, rowsFor, run, sampleRuns, watchEnv } from "./rail-fixtures.ts";

// A theme that makes colour visible in the output: <token>text</token>.
const tagTheme = {
  fg: (token: string, text: string) => `<${token}>${text}</${token}>`,
  bold: (text: string) => `<bold>${text}</bold>`,
} as unknown as Theme;

const EMOJI = /\p{Emoji_Presentation}|\uFE0F/u;
const WIDTHS = [34, 36, 38];

function rail(nodes: ReturnType<typeof rowsFor>, width: number, theme?: Theme) {
  const comp = new SwarmRailComponent(nodes, true, { ...DEFAULT_LAYOUT }, { onClose: () => {}, onSaveLayout: () => {} }, undefined, theme);
  return { comp, lines: comp.render(width) };
}

const treeLines = (lines: string[]) => lines.slice(0, lines.findIndex((l) => l.includes("%")));

test("stateMark: one glyph per watcher state, single-width, no emoji", () => {
  const expect: Record<RailState, [string, string]> = {
    working: ["●", "thinkingText"],
    tool: ["●", "thinkingText"],
    "waiting-child": ["◌", "muted"],
    idle: ["○", "muted"],
    stalled: ["!", "warning"],
    dead: ["✖", "error"],
    orphaned: ["!", "warning"],
    failed: ["✖", "error"],
    done: ["✔", "success"],
    manager: ["●", "thinkingText"],
  };
  for (const [state, [glyph, color]] of Object.entries(expect) as [RailState, [string, string]][]) {
    const mark = stateMark(state);
    assert.equal(mark.glyph, glyph, state);
    assert.equal(mark.color, color, state);
    assert.equal(visibleWidth(mark.glyph), 1, `${state} glyph is single-width`);
    assert.equal(EMOJI.test(mark.glyph), false, `${state} glyph is not emoji`);
  }
});

test("model mapping: the watcher state of each run reaches the rail row unchanged", () => {
  const runs: RunInfo[] = [
    run({ runId: "w", state: "running" }),
    run({ runId: "t", state: "running", currentTool: { name: "bash", preview: "ls", sinceMs: NOW - 1000 } }),
    run({ runId: "s", state: "running", streamMs: NOW - 10 * MIN, lastChangeMs: NOW - 10 * MIN }),
    run({ runId: "d", state: "running", pid: 77, lastChangeMs: NOW - 5000 }),
    run({ runId: "i", state: "paused" }),
    run({ runId: "c", state: "complete" }),
    run({ runId: "f", state: "failed" }),
  ];
  const rows = rowsFor(runs, { env: watchEnv({ pidAlive: (pid) => pid !== 77 }) });
  const byId = Object.fromEntries(rows.map((r) => [r.id, r.state]));
  assert.equal(byId.w, "working");
  assert.equal(byId.t, "tool");
  assert.equal(byId.s, "stalled");
  assert.equal(byId.d, "dead");
  assert.equal(byId.i, "idle");
  assert.equal(byId.c, "done");
  assert.equal(byId.f, "failed");
});

for (const width of WIDTHS) {
  test(`rows at width ${width}: columns right-aligned, label truncated, nothing wraps, single-width`, () => {
    const runs = sampleRuns();
    runs.push(run({ runId: "long", agent: "a-very-long-agent-name-that-cannot-fit-the-rail-at-all", parentId: "lead-tui", tokens: 1_234_000, lastChangeMs: NOW - 2 * 60 * 60_000 - 5 * MIN }));
    const nodes = rowsFor(runs);
    const { lines } = rail(nodes, width);
    const rows = treeLines(lines);
    assert.ok(rows.length >= 6, "tree rows present");
    for (const line of lines) {
      assert.ok(visibleWidth(line) <= width, `line fits ${width}: ${JSON.stringify(line)} (${visibleWidth(line)})`);
      assert.equal(EMOJI.test(line), false, "no emoji code points");
    }
    const long = lines.find((l) => l.includes("a-very"));
    assert.ok(long, "long label row rendered");
    assert.match(long, /…/, "long label is cut with an ellipsis");
    // Timer (own age) and tokens are the last two fixed columns, right-aligned.
    assert.ok(long.endsWith(`${"2h05m".padStart(TIMER_COL)} ${"1.2M".padStart(TOKENS_COL)}`), `columns: ${JSON.stringify(long)}`);
    const short = lines.find((l) => l.includes("dev-keys"));
    assert.ok(short);
    assert.ok(short.endsWith(`${"5s".padStart(TIMER_COL)} ${"3k".padStart(TOKENS_COL)}`), "tokens column");
    const cells = treeRowCells(nodes[nodes.length - 1]!, false, width - 3, false);
    assert.equal(cells.timer.length, TIMER_COL);
    assert.equal(cells.tokens.length, TOKENS_COL);
  });
}

test("stalled row: timer text in the warning colour, glyph !", () => {
  const nodes = rowsFor([run({ runId: "stuck", agent: "stuck-dev", state: "running", streamMs: NOW - 10 * MIN, lastChangeMs: NOW - 10 * MIN })]);
  const { lines } = rail(nodes, 36, tagTheme);
  const row = lines.find((l) => l.includes("stuck-dev"));
  assert.ok(row);
  assert.match(row, /<warning>!<\/warning>/);
  assert.match(row, /<warning>\s*10m<\/warning>/, "timer in warning colour");
  assert.doesNotMatch(row, /<dim>[^<]*stuck-dev/, "label is not dimmed");
});

test("dead row: whole row dim, red ✖ glyph", () => {
  const nodes = rowsFor([run({ runId: "gone", agent: "gone-dev", pid: 4242 })], { env: watchEnv({ pidAlive: () => false }) });
  assert.equal(nodes[1]?.state, "dead");
  const { lines } = rail(nodes, 36, tagTheme);
  const row = lines.find((l) => l.includes("gone-dev"));
  assert.ok(row);
  assert.match(row, /<error>✖<\/error>/);
  assert.match(row, /<dim>[^<]*gone-dev[^<]*<\/dim>/, "label dim");
  assert.match(row, /<dim>\s*5s<\/dim>/, "timer dim");
  assert.doesNotMatch(row, /<warning>/);
});

test("orphaned row: whole row dim, warning ! glyph (not the red cross, not a notice colour)", () => {
  const nodes = rowsFor([run({ runId: "lost", agent: "lost-dev", pid: 4242, parentId: "wf", parentState: "stopped", lastChangeMs: NOW - 30 * MIN })], {
    env: watchEnv({ pidAlive: () => true }),
  });
  assert.equal(nodes[1]?.state, "orphaned");
  const { lines } = rail(nodes, 36, tagTheme);
  const row = lines.find((l) => l.includes("lost-dev"));
  assert.ok(row);
  assert.match(row, /<warning>!<\/warning>/);
  assert.doesNotMatch(row, /<error>/);
  assert.match(row, /<dim>[^<]*lost-dev[^<]*<\/dim>/, "label dim");
});

test("collapsed lead rolls up 'N workers' and the summed subtree tokens", () => {
  const runs = sampleRuns();
  const leadRow = () => rail(rowsFor(runs), 38, tagTheme);
  // expanded: own tokens only, no roll-up text
  let row = leadRow().lines.find((l) => l.includes("TUI Lead"));
  assert.ok(row);
  assert.doesNotMatch(row, /workers?/);
  assert.match(row, / 4k<\/dim>$/, "own tokens 4000");

  // collapse with Space: the lead is selected (first active row below the Manager)
  const { comp, lines } = leadRow();
  assert.equal(comp.getSelectedNode()?.id, "lead-tui");
  comp.handleInput(" ");
  const after = comp.render(38);
  row = after.find((l) => l.includes("3 workers"));
  assert.ok(row);
  assert.match(row, /· 3 workers/, "roll-up count");
  // 4000 + 3000 + 2000 + 3000 = 12000
  assert.match(row, / 12k<\/dim>$/, "summed subtree tokens");
  assert.equal(after.some((l) => l.includes("dev-mermaid")), false, "children hidden while collapsed");
  assert.equal(lines.length, after.length, "collapse does not change the rail height");
  comp.handleInput(" ");
  assert.ok(comp.render(38).some((l) => l.includes("dev-mermaid")), "expands again");
});

test("focused pane border is indigo (theme border); the other pane keeps the dim border", () => {
  const nodes = rowsFor(sampleRuns());
  const { comp } = rail(nodes, 36, tagTheme);
  let lines = comp.render(36);
  const tree = lines.find((l) => l.includes("TUI Lead"))!;
  const tx = lines[lines.length - 1]!;
  assert.equal(comp.getFocusPane(), "tree");
  assert.ok(tree.startsWith("<border>│</border>"), "tree pane indigo when focused");
  assert.ok(tx.startsWith("<borderMuted>│</borderMuted>"), "transcript pane dim when not focused");

  comp.handleInput("\t");
  lines = comp.render(36);
  assert.ok(lines.find((l) => l.includes("TUI Lead"))!.startsWith("<borderMuted>│</borderMuted>"), "tree dim after Tab");
  assert.ok(lines[lines.length - 1]!.startsWith("<border>│</border>"), "transcript indigo after Tab");
});

test("end to end: a stalled run dir on disk renders as a stalled row", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "rail-runs-"));
  try {
    const dir = path.join(root, "run-stuck-0001");
    fs.mkdirSync(dir);
    const now = Date.now();
    fs.writeFileSync(
      path.join(dir, "status.json"),
      JSON.stringify({ runId: "run-stuck-0001", mode: "single", state: "running", agent: "stuck-dev", lastActivityAt: now - 10 * MIN, startedAt: now - 11 * MIN, totalTokens: { total: 1500 } }),
    );
    const rows = scanRailNodes(root, newScanCache(), { leadsMode: false }, now);
    const stuck = rows.find((r) => r.id === "run-stuck-0001");
    assert.equal(stuck?.state, "stalled");
    assert.equal(stuck?.stallKind, "model");
    assert.equal(stuck?.tokens, 1500);
    const { lines } = rail(rows, 36, tagTheme);
    assert.match(lines.find((l) => l.includes("stuck-dev"))!, /<warning>!<\/warning>/);
    assert.equal(buildForest([], watchEnv()).length, 0);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("transcript pane reads the run's session JSONL (user, assistant text, tool call, tool result)", async () => {
  const { loadTranscript } = await import("./model.ts");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rail-tx-"));
  try {
    const file = path.join(dir, "session.jsonl");
    const lines = [
      { type: "message", message: { role: "user", content: [{ type: "text", text: "Fix the parser" }] } },
      { type: "message", message: { role: "assistant", content: [{ type: "text", text: "On it." }, { type: "toolCall", name: "bash", arguments: { command: "npm test" } }] } },
      { type: "message", message: { role: "toolResult", toolName: "bash", isError: false, content: [{ type: "text", text: "12 pass" }] } },
    ];
    fs.writeFileSync(file, lines.map((l) => JSON.stringify(l)).join("\n") + "\n");
    const [row] = rowsFor([run({ runId: "tx-1", agent: "tx-dev", sessionFile: file })]).slice(1);
    assert.ok(row);
    const tx = loadTranscript(row);
    assert.deepEqual(tx, ["› Fix the parser", "On it.", "● bash npm test", "  └ [bash] 12 pass"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("rail keeps live and recent runs; old finished runs drop out unless a live run is under them", () => {
  const nodes = rowsFor([
    run({ runId: "old-done", agent: "old-dev", state: "complete", lastChangeMs: NOW - 3 * 60 * MIN }),
    run({ runId: "new-done", agent: "new-dev", state: "complete", lastChangeMs: NOW - 10 * MIN }),
    run({ runId: "old-lead", agent: "old-lead", kind: "lead", state: "complete", lastChangeMs: NOW - 3 * 60 * MIN }),
    run({ runId: "live-kid", agent: "live-kid", parentId: "old-lead", lastChangeMs: NOW - 5000 }),
  ], { leadsMode: true });
  const names = nodes.map((n) => n.name);
  assert.equal(names.includes("old-dev"), false, "old finished run is hidden");
  assert.equal(names.includes("new-dev"), true, "recent finished run is kept");
  assert.equal(names.includes("old-lead"), true, "old run kept while a live run is under it");
  assert.equal(names.includes("live-kid"), true);
});
