import { test } from "node:test";
import assert from "node:assert/strict";
import { describeLoop, detectLoop, LoopWatch } from "./detect.ts";
import { caseTable, LOOP_LINE, namedCalls, numberedList, prose } from "./fixtures.ts";

// Feeds text through the watcher the way the stream does and returns the first report with its position.
function firstReport(text: string, every: number, chunk: number, opts = {}) {
  const watch = new LoopWatch(every, opts);
  for (let i = 0; i < text.length; i += chunk) {
    const report = watch.push(text.slice(i, i + chunk));
    if (report) return { report, at: Math.min(i + chunk, text.length) };
  }
  return undefined;
}

function babble(length: number): string {
  let s = 5;
  let text = "";
  while (text.length < length) {
    s = (s * 1103515245 + 12345) >>> 0;
    text += (s >> 16) & 1 ? "wait " : "no ";
  }
  return text;
}

test("a block repeated four times at the tail is a loop", () => {
  const r = detectLoop(prose(1000, 7) + LOOP_LINE.repeat(4));
  assert.equal(r?.kind, "block");
});

test("the same sentence six times in the recent window is a loop", () => {
  const filler = prose(3000, 3).split(". ");
  let text = "";
  for (let i = 0; i < 6; i++) text += "Maybe the cached value is stale here. " + filler[i] + ". ";
  const r = detectLoop(text);
  assert.equal(r?.kind, "sentence");
});

// Distinct reasoning sentences, each at least 25 characters, none repeated.
function distinctSentences(n: number): string[] {
  const subjects = "reader writer cache parser router builder linker loader socket queue".split(" ");
  const out: string[] = [];
  for (let i = 0; out.length < n; i++) out.push(`The ${subjects[i % subjects.length]} number ${i} reports value ${(i * 37) % 101} today.`);
  return out;
}

test("a sentence that comes back every three or four sentences is a loop, while it is still repeating", () => {
  const same = "The parser needs the cache flag set before the build starts.";
  const f = distinctSentences(8);
  const text = [same, f[0], f[1], same, f[2], f[3], f[4], same, f[5], f[6], f[7], same].join(" ");
  const r = detectLoop(text);
  assert.equal(r?.kind, "repeat");
  assert.equal(describeLoop(r!), "one sentence repeats 4 times in the recent text");
});

test("a three-sentence cycle repeated three times at the end is a loop", () => {
  const cycle = ["Check the cache before the build runs.", "Read the log for the failing step.", "Then retry the build once."];
  const r = detectLoop([...distinctSentences(4), ...cycle, ...cycle, ...cycle].join(" "));
  assert.equal(r?.kind, "repeat");
  assert.equal(describeLoop(r!), "a cycle of 3 sentences repeats 3 times at the end");
});

test("a long reasoning text of distinct sentences is not a loop", () => {
  assert.equal(detectLoop(distinctSentences(120).join(" ")), null);
  assert.equal(detectLoop(prose(5000, 11)), null);
});

test("random two-word babble has a low unique 5-gram ratio", () => {
  assert.equal(detectLoop(babble(3500))?.kind, "ngram");
});

test("the n-gram threshold is configurable", () => {
  assert.equal(detectLoop(babble(3500), { uniqueNgramRatio: 0 }), null);
});

test("a loop is caught within one check interval", () => {
  const normal = prose(3000, 11);
  const text = normal + LOOP_LINE.repeat(100);
  const hit = firstReport(text, 2000, 20);
  assert.ok(hit, "loop not detected");
  assert.ok(hit.at - normal.length <= 2000 + 20, `detected ${hit.at - normal.length} chars after the loop began`);
});

test("20000 distinct characters of reasoning prose are not flagged", () => {
  assert.equal(firstReport(prose(20000, 42), 2000, 37), undefined);
});

test("20000 characters of a list of similar lines are not flagged", () => {
  assert.equal(firstReport(numberedList(20000), 2000, 37), undefined);
});

test("20000 characters of a code table with similar lines are not flagged", () => {
  assert.equal(firstReport(caseTable(20000), 2000, 37), undefined);
});

test("20000 characters of similar calls differing in one token are not flagged", () => {
  assert.equal(firstReport(namedCalls(20000), 2000, 37), undefined);
});

test("detectLoop on a 6000 character prose input runs under 5 ms", () => {
  const input = prose(6000, 99);
  detectLoop(input);
  let best = Number.POSITIVE_INFINITY;
  for (let i = 0; i < 20; i++) {
    const t0 = performance.now();
    detectLoop(input);
    best = Math.min(best, performance.now() - t0);
  }
  assert.ok(best < 5, `took ${best.toFixed(2)} ms`);
});

test("detectLoop on a 6000 character list input runs under 5 ms", () => {
  const input = numberedList(6000);
  detectLoop(input);
  let best = Number.POSITIVE_INFINITY;
  for (let i = 0; i < 20; i++) {
    const t0 = performance.now();
    detectLoop(input);
    best = Math.min(best, performance.now() - t0);
  }
  assert.ok(best < 5, `took ${best.toFixed(2)} ms`);
});
