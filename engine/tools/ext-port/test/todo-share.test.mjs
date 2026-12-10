// Pure aggregation of the TODO share table (table/todo-share.mjs): totals, percentages, category shares.
import { test } from "node:test";
import assert from "node:assert/strict";
import { afterCounts, beforeCounts, categoryShares, countTodoLines, parseTriage, pct, summarize } from "../table/todo-share.mjs";

// Two small report-like objects, one per run (the after one is a v3 report.json shape).
const reportA = {
  ext: "alpha",
  totalSourceLines: 200,
  todoLinesAll: 60,
  sourceFileLines: [
    { file: "alpha/index.ts", nonBlankLines: 120 },
    { file: "_shared/x.ts", nonBlankLines: 80 },
  ],
  todoByCategory: {
    "regex-string": { statements: 2, lines: 10 },
    other: { statements: 1, lines: 0 },
    timers: { statements: 3, lines: 50 },
  },
};
const reportB = {
  ext: "beta",
  sourceFileLines: [{ file: "beta/index.ts", nonBlankLines: 50 }],
  todoByCategory: {
    "regex-string": { statements: 1, lines: 5 },
    "node-fs-path-os": { statements: 1, lines: 20 },
  },
};

test("afterCounts: TODO is the sum of todoByCategory, source is totalSourceLines", () => {
  assert.deepEqual(afterCounts(reportA), { todo: 60, source: 200 });
  // without totalSourceLines the sum of sourceFileLines is used
  assert.deepEqual(afterCounts(reportB), { todo: 25, source: 50 });
});

test("beforeCounts: lib.rs placeholders plus the unfollowed lines, over index.ts plus the same lines", () => {
  // before run of alpha: 40 placeholders in lib.rs; the 80 lines of _shared/x.ts were not followed by v2
  assert.deepEqual(beforeCounts({ libTodo: 40, indexLines: 120, unfollowedLines: 80 }), { todo: 120, source: 200 });
});

test("countTodoLines counts the placeholder lines only (the //! header is not one)", () => {
  const rs = [
    "//! Lines marked `TODO(port)` are not translated.",
    "// TODO(port:regex-string): let a = b;",
    "    // TODO(port:other): x",
    "// a normal comment",
    "fn f() {} // TODO(port): not at the start of the line",
  ].join("\n");
  assert.equal(countTodoLines(rs), 2);
});

test("pct rounds to one decimal and is null without source", () => {
  assert.equal(pct(1, 3), 33.3);
  assert.equal(pct(2, 3), 66.7);
  assert.equal(pct(0, 10), 0);
  assert.equal(pct(5, 0), null);
});

test("summarize: per-row percentages and totals over the complete rows only", () => {
  const rows = [
    { ext: "alpha", kind: "EXT", before: { todo: 120, source: 200 }, after: { todo: 60, source: 200 } },
    { ext: "beta", kind: "CORE", before: { todo: 30, source: 50 }, after: { todo: 25, source: 50 } },
    { ext: "gamma", kind: "DROP", before: { todo: 10, source: 10 }, after: null, afterError: "port exit 1" },
  ];
  const s = summarize(rows);
  assert.equal(s.rows[0].beforePct, 60);
  assert.equal(s.rows[0].afterPct, 30);
  assert.equal(s.rows[1].beforePct, 60);
  assert.equal(s.rows[1].afterPct, 50);
  assert.equal(s.rows[2].afterPct, null);
  // gamma has no after run: it is left out of both sides of the total
  assert.equal(s.total.count, 2);
  assert.deepEqual(s.total.before, { todo: 150, source: 250, pct: 60 });
  assert.deepEqual(s.total.after, { todo: 85, source: 250, pct: 34 });
});

test("categoryShares: EXT reports only, zero categories left out, sorted by lines then name", () => {
  const reports = [
    { ext: "alpha", kind: "EXT", todoByCategory: reportA.todoByCategory },
    { ext: "beta", kind: "EXT", todoByCategory: reportB.todoByCategory },
    { ext: "core", kind: "CORE", todoByCategory: { timers: { statements: 9, lines: 999 } } },
  ];
  const c = categoryShares(reports);
  assert.equal(c.extCount, 2);
  assert.equal(c.totalLines, 85);
  assert.deepEqual(c.rows, [
    { category: "timers", lines: 50, share: 58.8, extensions: 1 },
    { category: "node-fs-path-os", lines: 20, share: 23.5, extensions: 1 },
    { category: "regex-string", lines: 15, share: 17.6, extensions: 2 },
  ]);
});

test("categoryShares: a tie in lines is ordered by category name", () => {
  const c = categoryShares([
    { ext: "a", kind: "EXT", todoByCategory: { zeta: { statements: 1, lines: 4 }, alpha: { statements: 1, lines: 4 } } },
  ]);
  assert.deepEqual(c.rows.map((r) => r.category), ["alpha", "zeta"]);
});

test("parseTriage reads the kind of each extension row and ignores other tables", () => {
  const md = [
    "| extension | lines | decision | notes |",
    "|---|---|---|---|",
    "| away | 676 | EXT (on by default) | pilot |",
    "| status-line | 3583 | CORE (TUI) | footer |",
    "| packages | 51 | DROP | Node |",
    "| MCP client | BORROW rmcp | x | y |",
  ].join("\n");
  const m = parseTriage(md);
  assert.equal(m.get("away"), "EXT");
  assert.equal(m.get("status-line"), "CORE");
  assert.equal(m.get("packages"), "DROP");
  assert.equal(m.has("MCP client"), false);
  assert.equal(m.size, 3);
});
