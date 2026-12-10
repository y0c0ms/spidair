import { test } from "node:test";
import assert from "node:assert/strict";
import { DEFAULT_MIN_LINES, findPasteBlocks, normalizeConfig, referenceLine, replaceBlocks } from "./logic.ts";

test("normalizeConfig: defaults for a missing namespace", () => {
  assert.deepEqual(normalizeConfig({ enabled: true, minLines: DEFAULT_MIN_LINES, ask: true }), { enabled: true, minLines: 25, ask: true });
});

test("normalizeConfig: only false turns enabled or ask off, and minLines must be a whole number of at least 1", () => {
  assert.equal(normalizeConfig({ enabled: false }).enabled, false);
  assert.equal(normalizeConfig({ enabled: "no" }).enabled, true);
  assert.equal(normalizeConfig({ ask: false }).ask, false);
  assert.equal(normalizeConfig({ ask: 0 }).ask, true);
  for (const bad of [0, -3, 2.5, "10", null]) assert.equal(normalizeConfig({ minLines: bad }).minLines, 25, String(bad));
  assert.equal(normalizeConfig({ minLines: 40 }).minLines, 40);
});

test("findPasteBlocks: a paste of at least minLines lines is a block where it sits", () => {
  const big = "a\nb\nc";
  const prompt = `intro\n${big}\noutro`;
  assert.deepEqual(findPasteBlocks(prompt, [big], 3), [{ start: 6, end: 11, text: big, lines: 3 }]);
  assert.deepEqual(findPasteBlocks(prompt, [big], 4), []);
});

test("findPasteBlocks: the same paste twice is found twice, and no occurrence is claimed twice", () => {
  const big = "x\ny";
  const blocks = findPasteBlocks(`${big}\n${big}`, [big, big], 2);
  assert.deepEqual(blocks.map((b) => b.start), [0, 4]);
});

test("findPasteBlocks: blocks come out in prompt order, whatever the paste order", () => {
  const first = "1\n2";
  const second = "3\n4";
  const blocks = findPasteBlocks(`${second} and ${first}`, [first, second], 2);
  assert.deepEqual(blocks.map((b) => b.text), [second, first]);
});

test("findPasteBlocks: an empty paste is ignored", () => {
  assert.deepEqual(findPasteBlocks("abc", [""], 1), []);
});

test("referenceLine: path, lines, chars, and the first 80 characters of the first line", () => {
  const text = `${"z".repeat(100)}\nsecond`;
  const line = referenceLine({ block: { start: 0, end: text.length, text, lines: 2 }, path: "/s/attachments/paste-t-1.txt" });
  assert.equal(line, `[Pasted text saved to /s/attachments/paste-t-1.txt: 2 lines, ${text.length} chars. Read or grep it as needed; first line: "${"z".repeat(80)}"]`);
});

test("replaceBlocks: keeps the text around each block", () => {
  const a = "A\nA";
  const b = "B\nB";
  const prompt = `head ${a} mid ${b} tail`;
  const starts = { a: prompt.indexOf(a), b: prompt.indexOf(b) };
  const saved = [
    { block: { start: starts.b, end: starts.b + b.length, text: b, lines: 2 }, path: "/p/2.txt" },
    { block: { start: starts.a, end: starts.a + a.length, text: a, lines: 2 }, path: "/p/1.txt" },
  ];
  const out = replaceBlocks(prompt, saved);
  assert.equal(out, `head ${referenceLine(saved[1])} mid ${referenceLine(saved[0])} tail`);
});
