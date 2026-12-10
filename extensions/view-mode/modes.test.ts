import { test } from "node:test";
import assert from "node:assert/strict";
import {
  argPairs,
  callRows,
  DEFAULT_VIEW_MODE,
  glyphSeg,
  headerRow,
  hexSgr,
  hiddenThinkingLabel,
  isSubagentTool,
  nextMode,
  parseMode,
  promptMarkdown,
  resultRows,
  SUBAGENT_HEX,
  thinkingLabel,
  thinkingMarkdown,
  WORK_EXPANDED_LINES,
  WORK_HEAD_LINES,
  WORK_TAIL_LINES,
  type Row,
} from "./modes.ts";

const HINT = "ctrl+o to expand";
const collapsed = { expanded: false, expandHint: HINT };
const expanded = { expanded: true, expandHint: HINT };
const ok = { text: "", isError: false };

// Plain text of rows, one line per row.
const plain = (rows: Row[]) => rows.map((row) => row.map((seg) => seg.text).join("")).join("\n");
// One entry per row. Segments without a tone show as "-", and hex segments as "hex".
const tones = (rows: Row[]) => rows.map((row) => row.map((seg) => seg.tone ?? (seg.hex ? "hex" : "-")).join(","));
const lines = (count: number, prefix = "line") =>
  Array.from({ length: count }, (_, i) => `${prefix} ${i + 1}`).join("\n");

test("mode names: parse, cycle and default", () => {
  assert.equal(DEFAULT_VIEW_MODE, "work");
  assert.equal(nextMode("quiet"), "work");
  assert.equal(nextMode("work"), "full");
  assert.equal(nextMode("full"), "quiet");
  assert.equal(parseMode(" FULL "), "full");
  assert.equal(parseMode(" QUIET "), "quiet");
  assert.equal(parseMode("clean"), undefined);
  assert.equal(parseMode("loud"), undefined);
  assert.equal(parseMode(3), undefined);
});

test("subagent calls are the subagent tool, and no other name", () => {
  assert.equal(isSubagentTool("subagent"), true);
  assert.equal(isSubagentTool("subagents_enable"), false);
  assert.equal(isSubagentTool("grep"), false);
});

test("thinking: hidden in quiet, the level line in work, the text in full, and the hidden label follows the level", () => {
  assert.equal(thinkingLabel("medium"), "∴ Thinking level: medium");
  assert.equal(thinkingMarkdown("quiet", "the plan", "low"), "");
  assert.equal(thinkingMarkdown("work", "the plan", "medium"), "the plan");
  assert.equal(thinkingMarkdown("full", "the plan", "medium"), "the plan");
  assert.equal(hiddenThinkingLabel("quiet", "high"), "");
  assert.equal(hiddenThinkingLabel("work", "high"), "");
  assert.equal(hiddenThinkingLabel("full", "high"), undefined);
});

test("prompt: the glyph on the first line, the later lines indented under the text", () => {
  assert.equal(promptMarkdown("do it again"), "❯ do it again");
  assert.equal(promptMarkdown("first\nsecond"), "❯ first\n  second");
});

test("glyph colour: dim while running, muted on the pulse, green when done, red on error, indigo for subagent", () => {
  assert.deepEqual(glyphSeg("running", "bash"), { text: "●", tone: "dim" });
  assert.deepEqual(glyphSeg("running", "bash", true), { text: "●", tone: "muted" });
  assert.deepEqual(glyphSeg("ok", "bash"), { text: "●", tone: "success" });
  assert.deepEqual(glyphSeg("error", "bash"), { text: "●", tone: "error" });
  assert.deepEqual(glyphSeg("error", "subagent"), { text: "●", tone: "error" }, "a failed subagent call is red");
  assert.deepEqual(glyphSeg("running", "subagent"), { text: "●", hex: SUBAGENT_HEX });
  assert.deepEqual(glyphSeg("ok", "subagent"), { text: "●", hex: SUBAGENT_HEX });
  assert.equal(SUBAGENT_HEX, "#8F7FE3");
});

test("hexSgr wraps the text in a 24-bit foreground colour and resets it after", () => {
  assert.equal(hexSgr("#8F7FE3", "x"), "\x1b[38;2;143;127;227mx\x1b[39m");
});

test("arguments: key=value in the order the model sent them, JSON values, body text left out of edit and write", () => {
  assert.deepEqual(argPairs("bash", { command: "a\nb", timeout: 5 }), [
    ["command", '"a\\nb"'],
    ["timeout", "5"],
  ]);
  assert.deepEqual(argPairs("edit", { path: "a", oldText: "x", newText: "y" }), [["path", '"a"']]);
  assert.deepEqual(argPairs("write", { path: "a", content: "z" }), [["path", '"a"']]);
  assert.deepEqual(argPairs("subagent", { agent: "scout", task: "x" }), [
    ["agent", '"scout"'],
    ["task", '"x"'],
  ]);
});

test("the header holds every argument in full: a long task is never cut", () => {
  const task = "x".repeat(400);
  assert.equal(plain([headerRow("subagent", { task }, "ok")]), `● subagent task="${task}"`);
});

test("quiet hides calls; work shows the header; full adds the body of write; the diff of edit is in its result", () => {
  const edit = { path: "a.txt", oldText: "one", newText: "two" };
  assert.deepEqual(callRows("quiet", "edit", edit), []);
  assert.equal(callRows("work", "edit", edit).length, 1);
  assert.deepEqual(plain(callRows("full", "edit", edit)).split("\n"), ['● edit  a.txt']);
  assert.deepEqual(plain(callRows("full", "write", { path: "n", content: "x\ny" })).split("\n"), ['● write  n  2 lines', "  x", "  y"]);
  // While the content streams: line and byte counter, the last lines numbered, a cursor on the line being written.
  // Work shows the tail too (it goes away when the write finishes).
  for (const mode of ["full", "work"] as const) {
    assert.deepEqual(plain(callRows(mode, "write", { path: "n", content: "a\nb\nx\ny\nz" }, "running", false, undefined, { streaming: true, elapsedMs: 3200 })).split("\n"), [
      "● write  n  writing… 5 lines · 9 B · 3s",
      "   2  b",
      "   3  x",
      "   4  y",
      "  ▍5  z",
    ]);
  }
  // Longer files: the first 8 lines, then the hidden count; highlighted when a highlighter is given.
  const body = Array.from({ length: 20 }, (_, i) => `l${i}`).join("\n");
  const rows = callRows("full", "write", { path: "n.ts", content: body }, "ok", false, undefined, {
    expandHint: "ctrl+o to expand",
    highlight: (c) => c.split("\n").map((l) => `<${l}>`),
  });
  assert.equal(rows.length, 1 + 8 + 1);
  assert.equal(plain([rows[1]]), "  <l0>");
  assert.equal(plain([rows[9]]), "  ┄ 12 lines hidden · ctrl+o to expand ┄");
  assert.deepEqual(plain(callRows("full", "bash", { command: "ls", timeout: 9 })).split("\n"), [
    '● bash  $ ls',
  ]);
});

test("the pulse changes the running glyph between dim and muted", () => {
  assert.equal(callRows("work", "bash", { command: "x" }, "running", false)[0][0].tone, "dim");
  assert.equal(callRows("work", "bash", { command: "x" }, "running", true)[0][0].tone, "muted");
});

test("quiet hides all results; work keeps 2 first + 2 last lines; full 8 + 8; short results show whole", () => {
  assert.deepEqual(resultRows("quiet", "bash", ok, collapsed), []);
  assert.deepEqual(resultRows("quiet", "bash", { text: "boom", isError: true }, collapsed), []);
  assert.equal(plain(resultRows("work", "bash", { text: "a\nb\nc\nd\ne", isError: false }, collapsed)), "  a\n  b\n  c\n  d\n  e");
  assert.equal(
    plain(resultRows("work", "bash", { text: "a\nb\nc\nd\ne\nf\ng\nh\ni", isError: false }, collapsed)),
    "  a\n  b\n  ┄ 5 lines hidden · ctrl+o to expand ┄\n  h\n  i",
  );
  const full = resultRows("full", "bash", { text: lines(5000, "row"), isError: false }, collapsed);
  assert.equal(full.length, 17);
  assert.match(plain([full[8]]), /4984 lines hidden/);
});

test("a read shows no content unless expanded (its header has the path and range); errors still show", () => {
  assert.deepEqual(resultRows("work", "read", { text: "a\nb", isError: false }, collapsed), []);
  assert.deepEqual(resultRows("full", "read", { text: "a\nb", isError: false }, collapsed), []);
  assert.equal(plain(resultRows("full", "read", { text: "a\nb", isError: false }, expanded)), "  a\n  b");
  assert.match(plain(resultRows("work", "read", { text: "ENOENT", isError: true }, collapsed)), /ENOENT/);
});

test("results are dim and indented two spaces", () => {
  assert.deepEqual(tones(resultRows("work", "bash", { text: "a\nb", isError: false }, collapsed)), ["dim", "dim"]);
  assert.equal(plain(resultRows("work", "bash", { text: "a", isError: false }, collapsed)), "  a");
});

test("work caps at the preview lines, expanded at the expanded cap", () => {
  const work = resultRows("work", "bash", { text: lines(WORK_HEAD_LINES + WORK_TAIL_LINES + 4), isError: false }, collapsed);
  assert.equal(work.length, WORK_HEAD_LINES + WORK_TAIL_LINES + 1);
  const big = resultRows("work", "bash", { text: lines(WORK_EXPANDED_LINES + 100), isError: false }, expanded);
  assert.equal(big.length, WORK_EXPANDED_LINES + 1);
  assert.equal(plain([big.at(-1) ?? []]), `  ┄ 100 more lines (output capped at ${WORK_EXPANDED_LINES}) ┄`);
});

test("a failure is a red ✗ line in work and full, and hidden in quiet", () => {
  const bad = { text: "trace\nCommand exited with code 1", isError: true };
  assert.deepEqual(resultRows("quiet", "bash", bad, collapsed), []);
  assert.equal(plain(resultRows("work", "bash", bad, collapsed)), "✗ trace\n  Command exited with code 1");
  assert.equal(plain(resultRows("work", "bash", { text: "", isError: true }, collapsed)), "✗ tool failed");
  assert.deepEqual(tones(resultRows("work", "bash", bad, collapsed)), ["error", "error"]);
});

test("an image read leaves no body in work, because the header names the image", () => {
  assert.deepEqual(resultRows("work", "read", { text: "", isError: false, image: true }, collapsed), []);
});

test("a complete call waiting for the rest of the message says queued, with a hollow glyph", () => {
  const rows = callRows("work", "edit", { path: "a.ts" }, "running", false, undefined, { queued: true });
  assert.equal(plain(rows), "○ edit  a.ts  queued");
});

test("a card row with CRLF output or tabs keeps both borders in place", async () => {
  const { cardLines } = await import("./card.ts");
  const { visibleWidth } = await import("@earendil-works/pi-tui");
  const out = cardLines({ part: "bottom", lines: ["apiVersion: apps/v1\r", "\tkind: Deployment\r", "ok"], pad: 1, border: (s) => s }, 60);
  for (const l of out) {
    assert.ok(!/[\r\t]/.test(l), JSON.stringify(l));
    assert.equal(visibleWidth(l), 60);
  }
  assert.match(out[0], /│ apiVersion: apps\/v1\s+│$/);
  assert.match(out[1], /│     kind: Deployment\s+│$/);
});
