// Property test for the speech gate. A seeded generator builds 5000 strings from fragments of code, HTML, markdown,
// JSON, stack traces, URLs, shell commands, paths, numbers, emoji and control characters. For every string:
//   - if the validator accepts it, no forbidden shape is in it (checked by separate patterns written here), and
//   - the sentences handed to the TTS are exact slices of the input, so joining them with one space gives the input.
// Fixed seed: a failure reproduces. The oracle patterns are written again here on purpose, so the test does not
// reuse the validator's own rules to judge itself.
import assert from "node:assert/strict";
import { test } from "node:test";
import { MAX_CHARS, MAX_SENTENCES, validateSpeech } from "./validate.ts";

const SEED = 20261122;
const SAMPLES = 5000;

// mulberry32: a small seeded generator. Same seed, same strings.
function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const FRAGMENTS: Record<string, string[]> = {
  prose: [
    "The tests passed.", "I fixed the bug", "Should I continue", "Done", "All good", "Next step is review",
    "Two files changed", "Sorry about that", "Thanks!", "Nothing else is left", "It works now", "Great news",
    "The build is green", "We can ship this", "Want a summary", "That is a good result", "It's fine",
  ],
  code: [
    "const x = foo(bar);", "if (a == b) {", "return x;", "x => y", "import os", "def f(a, b):",
    "for i in range(10):", "}", "{", "};", "let total = a + b;", "SELECT * FROM users;",
  ],
  html: ["<div class=\"x\">hi</div>", "<br/>", "<script>alert(1)</script>", "<p>", "</p>", "a < b > c"],
  markdown: [
    "# Title", "## Sub", "| a | b |", "|---|---|", "- item", "* star", "**bold**", "`tick`", "```", "> quote",
    "1. one", "[link](text)", "__init__ runs",
  ],
  json: ['{"a": 1}', "[1, 2, 3]", '"key": "val"', '{"ok":true}', "null,"],
  trace: [
    "Traceback (most recent call last):", '  File "/home/u/app.py", line 10, in <module>', "TypeError: x is None",
    "    at Object.<anonymous> (/srv/x.js:10:5)", "Error: ENOENT: no such file or directory",
  ],
  urls: ["https://example.com/a?b=c", "www.site.org", "ftp://files.net/x", "git@github.com:me/repo.git", "see example.com"],
  shell: [
    "rm -rf /tmp/x && echo ok", "npm test | tee out.log", "sudo systemctl restart foo", "echo $HOME",
    "cat ~/.bashrc", "export A=1", "run --force now", "grep -r TODO .",
  ],
  paths: ["/usr/bin/env", "C:\\Users\\me", "./src/index.ts", "src/app/main.tsx", "~/notes.md", "config.yaml"],
  numbers: [
    "12345678901234567890", "3.14159265358979", "0x7f3a9c2e1b4d", "9f8e7d6c5b4a39281706", "1,000,000,000,000,000",
    "42", "7 files", "203.0.113.10", "localhost:8080", "2026-11-22",
  ],
  base64: ["aGVsbG8gd29ybGQgdGhpcyBpcyBhIHRlc3Q=", "SGVsbG8gV29ybGQ+Pz8/", "Zm9vYmFyYmF6cXV4MTIzNDU2"],
  emoji: ["\u2705", "\u274C", "\u{1F600}", "\u26A0", "\u{1F44D}", "\u{1F1EF}\u{1F1F5}"],
  unicode: ["caf\u00e9", "na\u00efve", "\u00d1and\u00fa", "\u201Cquoted\u201D", "\u2014", "\u2026", "\u0007"],
  flood: ["!!!!!!", "aaaaaaa", "=========", "....", "ok!!!!!"],
  punct: [".", "?", "!", "...", "?!", ",", ";", ":", "(", ")"],
  spaces: [" ", " ", "  ", "\t", "\n", "\r", "\u00a0", "\u200b"],
};
const CATEGORIES = Object.keys(FRAGMENTS);
const SEPARATORS = [" ", " ", " ", "", "  ", ". ", "\n", "\t", "? ", "! "];

function generate(next: () => number): string {
  const parts = 1 + Math.floor(next() * 6);
  let text = "";
  for (let i = 0; i < parts; i++) {
    // Prose is the most likely fragment, so a good share of the samples are speakable.
    const category = next() < 0.45 ? "prose" : CATEGORIES[Math.floor(next() * CATEGORIES.length)];
    const pool = FRAGMENTS[category];
    text += pool[Math.floor(next() * pool.length)];
    if (i < parts - 1) text += SEPARATORS[Math.floor(next() * SEPARATORS.length)];
  }
  return text;
}

// Independent oracle: a text with any of these must never be accepted.
const FORBIDDEN: Array<[string, RegExp]> = [
  ["markup or code character", /[`<>{}[\]|\\/~#*_=@$^&"]/],
  ["call syntax", /\w\(|\(\)/],
  ["command flag", /(?:^|\s)--?[A-Za-z]/],
  ["web address", /https?:|ftp:|file:|ssh:|git:|www\./i],
  ["dotted name", /[A-Za-z0-9]\.[A-Za-z]/],
  ["ip address", /\d{1,3}(?:\.\d{1,3}){3}/],
  ["host:port", /[A-Za-z]:\d/],
  ["double space", /  /],
  ["leading or trailing space", /^\s|\s$/],
  ["line break", /[\n\r]/],
  ["tab", /\t/],
  ["repeated run", /(.)\1{4,}/],
];

function longDigitRun(text: string): boolean {
  for (const match of text.matchAll(/\d[\d,.]*\d|\d/g)) {
    if (match[0].replace(/\D/g, "").length > 12) return true;
  }
  return false;
}

function forbiddenCharacter(text: string): string | null {
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp < 0x20 || cp === 0x7f) return `control U+${cp.toString(16)}`;
    if (cp > 0x7e && ch !== "\u2705" && ch !== "\u274C") return `character U+${cp.toString(16)}`;
  }
  return null;
}

test("every accepted text is free of forbidden shapes, and its sentences are exact slices", (t) => {
  const next = rng(SEED);
  let accepted = 0;
  let rejected = 0;
  const seen = new Set<string>();
  for (let i = 0; i < SAMPLES; i++) {
    const text = generate(next);
    seen.add(text);
    const verdict = validateSpeech(text);
    if (!verdict.ok) {
      rejected++;
      assert.ok(verdict.reasons.length > 0, `rejected without a reason: ${JSON.stringify(text)}`);
      continue;
    }
    accepted++;

    for (const [name, pattern] of FORBIDDEN) {
      assert.ok(!pattern.test(text), `accepted a ${name}: ${JSON.stringify(text)}`);
    }
    assert.equal(longDigitRun(text), false, `accepted a long number: ${JSON.stringify(text)}`);
    const longToken = [...text.matchAll(/[A-Za-z0-9+=]{16,}/g)].some((m) => m[0].length >= 24 || /\d/.test(m[0]));
    assert.equal(longToken, false, `accepted a long token: ${JSON.stringify(text)}`);
    const bad = forbiddenCharacter(text);
    assert.equal(bad, null, `accepted a ${bad}: ${JSON.stringify(text)}`);
    assert.ok(text.length <= MAX_CHARS, "length");

    // The TTS gets exactly the sentences. Each is an exact slice of the input at its place.
    const { sentences } = verdict;
    assert.ok(sentences.length >= 1 && sentences.length <= MAX_SENTENCES, "sentence count");
    assert.equal(sentences.join(" "), text, `sentences do not rebuild the input: ${JSON.stringify(text)}`);
    let at = 0;
    for (const sentence of sentences) {
      assert.ok(sentence.length > 0, "empty sentence");
      assert.equal(text.slice(at, at + sentence.length), sentence, "sentence is not an exact slice");
      at += sentence.length + 1;
    }
  }
  // The generator must exercise both outcomes, or the property above checks nothing useful.
  t.diagnostic(`samples ${SAMPLES}: accepted ${accepted}, rejected ${rejected}, distinct ${seen.size}`);
  assert.ok(accepted >= 500, `only ${accepted} accepted samples`);
  assert.ok(rejected >= 500, `only ${rejected} rejected samples`);
  // The generator repeats short texts, so this is only a sanity bound. A repeat-heavy generator would check little.
  assert.ok(seen.size >= SAMPLES * 0.8, `generator repeats too much: ${seen.size} distinct of ${SAMPLES}`);
});

test("the fuzz seed gives the same samples every run", () => {
  const a = rng(SEED);
  const b = rng(SEED);
  for (let i = 0; i < 100; i++) assert.equal(generate(a), generate(b));
});
