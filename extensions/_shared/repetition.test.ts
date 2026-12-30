import { test } from "node:test";
import assert from "node:assert/strict";
import { findChunkLoop, findSentenceLoop, ProseFilter, splitSentences, TextLoopWatch } from "./repetition.ts";

const OPTS = { chunkRepeats: 10, sentenceRepeats: 4 };
const SAME = "The parser needs the cache flag set before the build starts.";

// Distinct sentences, each at least 25 characters and different from the others.
function distinct(n: number, offset = 0): string[] {
  const subjects = "reader writer cache parser router builder linker loader socket queue".split(" ");
  const out: string[] = [];
  for (let i = offset; out.length < n; i++) out.push(`The ${subjects[i % subjects.length]} number ${i} reports value ${(i * 37) % 101} today.`);
  return out;
}

// Streams text in pieces of `size` characters and returns the first finding, if any.
function firstFinding(text: string, size: number): { finding: ReturnType<TextLoopWatch["push"]>; at: number } | undefined {
  const watch = new TextLoopWatch();
  for (let i = 0; i < text.length; i += size) {
    const finding = watch.push(text.slice(i, i + size), OPTS);
    if (finding) return { finding, at: i + size };
  }
  return undefined;
}

test("splitSentences breaks on sentence ends and newlines, collapses whitespace, and drops short and unfinished sentences", () => {
  assert.deepEqual(splitSentences("Short one. This sentence is long enough   to count.\nAnother line that is also long enough."), [
    "This sentence is long enough to count.",
    "Another line that is also long enough.",
  ]);
  assert.deepEqual(splitSentences("This sentence is long enough to count. This one is still being wri"), ["This sentence is long enough to count."]);
});

test("a sentence that comes back every three or four sentences is a loop, while it is still repeating at the end", () => {
  const fillers = distinct(12);
  const text = [SAME, fillers[0], fillers[1], SAME, fillers[2], fillers[3], fillers[4], SAME, fillers[5], fillers[6], fillers[7], SAME].join(" ");
  assert.deepEqual(findSentenceLoop(text), { kind: "sentence", text: SAME, count: 4 });
});

test("a repeated sentence that is no longer at the end is not a loop", () => {
  const fillers = distinct(12);
  const text = [SAME, fillers[0], SAME, fillers[1], SAME, fillers[2], SAME, ...fillers.slice(3, 11)].join(" ");
  assert.equal(findSentenceLoop(text), null);
});

test("three repeats of a cycle of 3 sentences at the end are a loop", () => {
  const cycle = ["Check the cache before the build runs.", "Read the log for the failing step.", "Then retry the build once."];
  const text = [...distinct(5), ...cycle, ...cycle, ...cycle].join(" ");
  assert.deepEqual(findSentenceLoop(text), { kind: "cycle", text: cycle.join(" | "), count: 3 });
});

test("cycles of 2 and 4 sentences are found; a 5-sentence cycle is out of range", () => {
  const two = ["Open the file and read the header.", "Close it and open it again."];
  assert.equal(findSentenceLoop([...distinct(3), ...two, ...two, ...two].join(" "))?.kind, "cycle");
  const four = [...two, "Count the lines in the file again.", "Compare them with the last run."];
  assert.equal(findSentenceLoop([...distinct(3), ...four, ...four, ...four].join(" "))?.kind, "cycle");
  const five = [...four, "Note that the total did not change."];
  assert.equal(findSentenceLoop([...distinct(3), ...five, ...five, ...five].join(" ")), null);
});

test("a long reasoning text of distinct sentences is not a loop", () => {
  assert.equal(findSentenceLoop(distinct(200).join(" ")), null);
});

test("a chunk repeated at a steady gap without sentence ends is a loop", () => {
  const text = "we retry the parser and read the output again ".repeat(12);
  const found = findChunkLoop(text);
  assert.equal(found?.kind, "chunk");
  assert.equal(found?.text.length, 50);
});

test("a list of distinct items with a shared 50-character prefix is not a chunk loop", () => {
  const items = Array.from({ length: 30 }, (_, i) => `The reviewer confirms that the following item is correct: item ${i} has value ${(i * 7) % 13}.`);
  const text = items.join("\n");
  assert.equal(findChunkLoop(text), null);
  assert.equal(findSentenceLoop(text), null);
});

test("the prose filter drops fenced code blocks and table rows, and keeps the lines around them", () => {
  const filter = new ProseFilter();
  let out = "";
  const text = "Here is the plan.\n```ts\nconst x = 1;\n```\n| a | b |\n|---|---|\nNext step follows here.\n";
  for (let i = 0; i < text.length; i += 7) out += filter.push(text.slice(i, i + 7));
  assert.equal(out, "Here is the plan.\nNext step follows here.\n");
});

test("code block lines repeated many times are not a text loop; the same lines outside a fence are", () => {
  const line = "    retry_budget = config.retries_value;\n";
  const inFence = "```python\n" + line.repeat(30) + "```\n";
  assert.equal(firstFinding(inFence, 20), undefined);
  const outside = "Here are the values.\n" + line.repeat(30);
  assert.equal(firstFinding(outside, 20)?.finding?.kind, "sentence");
});

test("streamed in small pieces, a 3-sentence cycle is found once it has repeated", () => {
  const cycle = "Check the cache before the build runs. Read the log for the failing step. Then retry the build once. ";
  const text = "Plan: " + cycle.repeat(10);
  const hit = firstFinding(text, 20);
  assert.equal(hit?.finding?.kind, "cycle");
  assert.ok(hit !== undefined && hit.at < text.length, "found before the text ends");
});
