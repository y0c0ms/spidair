import { test } from "node:test";
import assert from "node:assert/strict";
import { CONTEXT_LINES, diffStats, parseDisplayDiff, viewRows, type DiffRow } from "./diff.ts";

// Context lines 1 to 20 with line 10 replaced: the shape of a single change in a long file.
const LONG_CHANGE = Array.from({ length: 20 }, (_, i) => (i + 1 === 10 ? "-10 old\n+10 new" : ` ${i + 1} t${i + 1}`)).join("\n");

test("display lines: context, removed and added, with the numbers Pi wrote", () => {
  assert.deepEqual(parseDisplayDiff(" 1 keep\n-2 old\n+2 new\n 3 end"), [
    { type: "context", oldNo: 1, newNo: 1, text: "keep" },
    { type: "change", left: { kind: "removed", no: 2, text: "old" }, right: { kind: "added", no: 2, text: "new" } },
    { type: "context", oldNo: 3, newNo: 3, text: "end" },
  ]);
});

test("a removed run and the added run after it pair line by line; the extra lines stand alone", () => {
  const rows = parseDisplayDiff("-1 a\n-2 b\n+1 x");
  assert.deepEqual(rows, [
    { type: "change", left: { kind: "removed", no: 1, text: "a" }, right: { kind: "added", no: 1, text: "x" } },
    { type: "change", left: { kind: "removed", no: 2, text: "b" }, right: undefined },
  ]);
});

test("an addition only: the new line has its new number, the context after it has the new number too", () => {
  const rows = parseDisplayDiff(" 1 a\n+2 new\n 2 b");
  assert.deepEqual(rows, [
    { type: "context", oldNo: 1, newNo: 1, text: "a" },
    { type: "change", left: undefined, right: { kind: "added", no: 2, text: "new" } },
    { type: "context", oldNo: 2, newNo: 3, text: "b" },
  ]);
  assert.deepEqual(diffStats(rows), { added: 1, removed: 0 });
});

test("a deletion only: the context after it has the new number, one less", () => {
  const rows = parseDisplayDiff(" 1 a\n-2 gone\n 3 c");
  assert.deepEqual(rows[2], { type: "context", oldNo: 3, newNo: 2, text: "c" });
  assert.deepEqual(diffStats(rows), { added: 0, removed: 1 });
});

test("lines Pi leaves out become one gap with their exact count", () => {
  const rows = parseDisplayDiff(" 50 x\n-51 y\n+51 z\n 52 w");
  assert.deepEqual(rows[0], { type: "gap", count: 49 });
  assert.deepEqual(rows[1], { type: "context", oldNo: 50, newNo: 50, text: "x" });
});

test("a gap in the middle of the diff is counted from the numbers", () => {
  const rows = parseDisplayDiff(" 1 a\n   ...\n 9 z");
  assert.deepEqual(rows, [
    { type: "context", oldNo: 1, newNo: 1, text: "a" },
    { type: "gap", count: 7 },
    { type: "context", oldNo: 9, newNo: 9, text: "z" },
  ]);
});

test("stats count the changed lines on each side", () => {
  assert.deepEqual(diffStats(parseDisplayDiff("-1 a\n-2 b\n+1 x")), { added: 1, removed: 2 });
  assert.deepEqual(diffStats(parseDisplayDiff(" 1 a")), { added: 0, removed: 0 });
});

test("collapsed: two unchanged rows on each side of a change, the rest hidden in runs", () => {
  const views = viewRows(parseDisplayDiff(LONG_CHANGE), true);
  const hidden = views.flatMap((v) => (v.type === "hidden" ? [`${v.count} ${v.where}`] : []));
  assert.deepEqual(hidden, ["7 above", "8 more"]);
  const shown = views.flatMap((v) => (v.type === "row" && v.row.type === "context" ? [v.row.oldNo] : []));
  assert.deepEqual(shown, [8, 9, 11, 12]);
  assert.equal(CONTEXT_LINES, 2);
});

test("collapsed: an unchanged run Pi left out is hidden with the other lines", () => {
  const views = viewRows(parseDisplayDiff(" 1 a\n 50 b\n-51 x\n+51 y\n 52 c"), true);
  const hidden = views.flatMap((v) => (v.type === "hidden" ? [`${v.count} ${v.where}`] : []));
  assert.deepEqual(hidden, ["49 above"]);
});

test("not collapsed: every row shows, and Pi's gaps show as unchanged runs", () => {
  const views = viewRows(parseDisplayDiff(" 50 x\n-51 y\n+51 z\n 52 w"), false);
  assert.deepEqual(views[0], { type: "hidden", count: 49, where: "unchanged" });
  assert.equal(views.filter((v) => v.type === "row").length, 3);
});

test("a diff with no change collapses to one hidden run", () => {
  const rows: DiffRow[] = parseDisplayDiff(" 1 a\n 2 b");
  assert.deepEqual(viewRows(rows, true), [{ type: "hidden", count: 2, where: "above" }]);
});
