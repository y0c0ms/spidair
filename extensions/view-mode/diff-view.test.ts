import { test } from "node:test";
import assert from "node:assert/strict";
import { visibleWidth } from "@earendil-works/pi-tui";
import { EditDiffView, fit, layoutRows, SIDE_BY_SIDE_COLS, wordSpans } from "./diff-view.ts";
import { parseDisplayDiff } from "./diff.ts";
import type { Seg } from "./modes.ts";

const plain = (row: readonly Seg[]) => row.map((seg) => seg.text).join("");
const EXPAND = "ctrl+o to expand";
const layout = (diff: string, width: number, collapsed = false) =>
  layoutRows(parseDisplayDiff(diff), { width, collapsed, expandHint: EXPAND });

// Context 1, one changed line (2), context 3. Starting at line 1 keeps the sample free of a leading hidden run.
const SAMPLE = " 1 keep\n-2 old text here\n+2 new text here\n 3 end";
// Context lines 1 to 20 with line 10 replaced: the shape of a single change in a long file.
const LONG_CHANGE = Array.from({ length: 20 }, (_, i) => (i + 1 === 10 ? "-10 old\n+10 new" : ` ${i + 1} t${i + 1}`)).join("\n");

test("160 columns: side by side, every row exactly 160 cells, the rule between the sides", () => {
  const rows = layout(SAMPLE, 160);
  assert.equal(rows.length, 3);
  for (const row of rows) assert.equal(visibleWidth(plain(row)), 160, plain(row));
  const change = plain(rows[1]);
  assert.ok(change.includes(" │ "), change);
  assert.ok(change.indexOf("old text here") < change.indexOf("new text here"), change);
  assert.ok(change.includes("2"), change);
});

test("the removed side is tinted red, the added side green, the changed words get the word tint", () => {
  const change = layout(SAMPLE, 160)[1];
  assert.ok(change.some((s) => s.text === "old" && s.bg === "searchMatchBg"));
  assert.ok(change.some((s) => s.text === "new" && s.bg === "searchMatchBg"));
  assert.ok(change.some((s) => s.text === " text here" && s.bg === "toolErrorBg"));
  assert.ok(change.some((s) => s.text === " text here" && s.bg === "toolSuccessBg"));
});

test("the bars mark the changed lines, red on the left and green on the right", () => {
  const change = layout(SAMPLE, 160)[1];
  assert.ok(change.some((s) => s.text === "▌" && s.tone === "toolDiffRemoved"));
  assert.ok(change.some((s) => s.text === "▌" && s.tone === "toolDiffAdded"));
});

test("unchanged rows carry no tint and no bar", () => {
  const rows = layout(SAMPLE, 160);
  assert.ok(rows[0].every((s) => s.bg === undefined && s.tone !== "toolDiffRemoved" && s.tone !== "toolDiffAdded"));
  assert.ok(rows[2].every((s) => s.bg === undefined && s.tone !== "toolDiffRemoved" && s.tone !== "toolDiffAdded"));
});

test("a multi-line change pairs the removed and added lines in turn", () => {
  const rows = layout(" 1 a\n-2 b\n-3 c\n+2 x\n+3 y\n 4 d", 160);
  assert.equal(rows.length, 4);
  assert.ok(plain(rows[1]).includes("b") && plain(rows[1]).includes("x"));
  assert.ok(plain(rows[2]).includes("c") && plain(rows[2]).includes("y"));
  for (const row of rows) assert.equal(visibleWidth(plain(row)), 160);
});

test("an addition only: the left side is blank, the right side is green", () => {
  const change = layout(" 1 a\n+2 new\n 2 b", 160)[1];
  assert.ok(change.some((s) => s.text === "▌" && s.tone === "toolDiffAdded"));
  assert.ok(!change.some((s) => s.tone === "toolDiffRemoved"));
  assert.equal(visibleWidth(plain(change)), 160);
});

test("a deletion only: the right side is blank, the left side is red", () => {
  const change = layout(" 1 a\n-2 gone\n 3 c", 160)[1];
  assert.ok(change.some((s) => s.text === "▌" && s.tone === "toolDiffRemoved"));
  assert.ok(!change.some((s) => s.tone === "toolDiffAdded"));
  assert.equal(visibleWidth(plain(change)), 160);
});

test("a very long line is cut with a visible … and every row keeps its width", () => {
  const long = "x".repeat(300);
  const rows = layout(` 1 a\n-2 ${long}\n+2 y`, 160);
  for (const row of rows) assert.equal(visibleWidth(plain(row)), 160);
  const change = rows[1];
  assert.ok(change.some((s) => s.text === "…" && s.tone === "muted"), plain(change));
});

test("tabs are drawn as spaces, never as a tab character", () => {
  const rows = layout("-1 \tfoo\n+1 \tbar", 160);
  assert.ok(!plain(rows[0]).includes("\t"));
  assert.ok(plain(rows[0]).includes("   foo"), plain(rows[0]));
});

test("wide characters keep every row exactly the width, and a cut never splits one", () => {
  const wide = "漢字".repeat(60);
  for (const width of [80, 120]) {
    for (const row of layout(`-1 ${wide}\n+1 ${wide}x`, width)) assert.equal(visibleWidth(plain(row)), width, `${width}: ${plain(row)}`);
  }
  const cut = fit([{ text: "漢字" }], 3);
  assert.equal(plain(cut.segs as Seg[]), "漢…");
  assert.equal(cut.used, 3);
});

test("80 columns: unified, one column, the removed line then the added line", () => {
  const rows = layout(SAMPLE, 80);
  assert.equal(rows.length, 4);
  assert.ok(!plain(rows[1]).includes("│"));
  assert.ok(plain(rows[1]).includes("old text here"));
  assert.ok(plain(rows[2]).includes("new text here"));
  for (const row of rows) assert.equal(visibleWidth(plain(row)), 80);
  assert.ok(SIDE_BY_SIDE_COLS > 80);
});

test("110 columns is the first width drawn side by side", () => {
  assert.ok(plain(layout(SAMPLE, 110)[1]).includes("│"));
  assert.ok(!plain(layout(SAMPLE, 109)[1]).includes("│"));
});

test("wordSpans: the common prefix and suffix stay plain, the middle is the change", () => {
  assert.deepEqual(wordSpans("a b c", "a x c"), { old: ["a ", "b", " c"], new: ["a ", "x", " c"] });
  assert.deepEqual(wordSpans("same", "same"), { old: ["same", "", ""], new: ["same", "", ""] });
});

test("fit cuts with a visible … that takes one cell, and leaves a fitting text alone", () => {
  const cut = fit([{ text: "abcdef" }], 4);
  assert.equal(plain(cut.segs as Seg[]), "abc…");
  assert.equal(cut.used, 4);
  const whole = fit([{ text: "ab" }], 5);
  assert.equal(plain(whole.segs as Seg[]), "ab");
  assert.equal(whole.used, 2);
});

test("collapse in work: seven lines above the first change, eight more after the last one, with the expand hint", () => {
  const rows = layout(LONG_CHANGE, 160, true);
  assert.equal(plain(rows[0]), "... 7 lines above");
  assert.equal(plain(rows.at(-1) ?? []), "... 8 more lines, ctrl+o to expand");
  assert.equal(rows.length, 7);
});

test("full (not collapsed): every row shows and nothing is hidden", () => {
  const rows = layout(LONG_CHANGE, 160, false);
  assert.equal(rows.length, 20);
  assert.ok(!rows.some((row) => plain(row).startsWith("...")));
});

test("the edit view: a header with the path and the counts, then the body, clean shows the header only", () => {
  const paint = (row: readonly Seg[]) => plain(row);
  const work = new EditDiffView({ path: "notes/a.ts", rows: parseDisplayDiff(SAMPLE), showBody: true, collapsed: true, expandHint: EXPAND, pad: 1, paint });
  const lines = work.render(160);
  assert.equal(lines[0], " notes/a.ts  diff +1 -1");
  assert.equal(lines.length, 4);
  for (const line of lines.slice(1)) assert.equal(visibleWidth(line), 160);

  const clean = new EditDiffView({ path: "notes/a.ts", rows: parseDisplayDiff(SAMPLE), showBody: false, collapsed: true, expandHint: EXPAND, pad: 1, paint });
  assert.deepEqual(clean.render(160), [" notes/a.ts  diff +1 -1"]);
});

test("the edit view at 80 columns draws unified rows at the padded width", () => {
  const view = new EditDiffView({ path: "a", rows: parseDisplayDiff(SAMPLE), showBody: true, collapsed: false, expandHint: EXPAND, pad: 1, paint: plain });
  const lines = view.render(80);
  assert.equal(lines.length, 5);
  for (const line of lines.slice(1)) assert.equal(visibleWidth(line), 80, line);
});
