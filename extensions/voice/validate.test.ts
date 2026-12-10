import assert from "node:assert/strict";
import { test } from "node:test";
import { MAX_CHARS, MAX_SENTENCES, splitSentences, validateSpeech } from "./validate.ts";

const ACCEPTED = [
  "Build passed.",
  "The tests passed, and the diff is small.",
  "Should I update the README?",
  "Ready \u2705 now.",
  "Three files changed and two tests were added.",
  "Done!",
  "It's 3 o'clock.",
  "We fixed 4 bugs. Two are left.",
  "Warm words; they matter.",
  "Ten thousand is 10000.",
  "Sorry, I dropped the connection.",
  "Wait... the build is done.",
  "Version 3.5 is out.",
];

// rule -> text that must be rejected for that rule (the first reason has that rule).
const REJECTED: Array<[string, string]> = [
  ["backtick", "Run `npm test` now."],
  ["angle", "<b>Done</b>"],
  ["braces", "Use the {config} object."],
  ["pipe", "| a | b |"],
  ["url", "See https://example.com for more."],
  ["slash", "Open the src/app folder."],
  ["tilde", "Open ~ later."],
  ["backslash", "Check C:\\Users now."],
  ["hash", "# Heading"],
  ["asterisk", "**bold** text here."],
  ["underscore", "snake_case_name changed."],
  ["equals", "Set x = 3 first."],
  ["at", "Mail me at a@b.co."],
  ["dollar", "The cost is $5 today."],
  ["double-quote", 'He said "yes" to it.'],
  ["dotted-name", "Edit the config.json file."],
  ["ip-address", "Local address is 127.0.0.1 now."],
  ["host-port", "Port is localhost:8080 now."],
  ["command-flag", "Run it with --force please."],
  ["call-syntax", "Run foo(bar) now."],
  ["double-space", "Two  spaces here."],
  ["edge-space", " Leading space."],
  ["newline", "Line one\nLine two."],
  ["control", "One\u0001two."],
  ["non-ascii", "Caf\u00e9 is open."],
  ["emoji", "Hi \ud83d\ude00 there."],
  ["long-number", "The count is 1234567890123456."],
  ["long-token", "Hash is 3f9a2b7c8d1e4f60 here."],
  ["flood", "Done!!!!! Really."],
  ["no-words", "1234 5678."],
  ["numbered-list", "Steps follow. 2) Run it."],
  ["bullet", "- first item"],
  ["sentence-count", "One. Two. Three. Four. Five. Six. Seven. Eight. Nine."],
];

test("ordinary spoken sentences pass, and come back unchanged", () => {
  for (const text of ACCEPTED) {
    const verdict = validateSpeech(text);
    assert.equal(verdict.ok, true, `should pass: ${text}`);
    if (verdict.ok) assert.equal(verdict.sentences.join(" "), text);
  }
});

test("each forbidden shape is rejected with its own rule", () => {
  for (const [rule, text] of REJECTED) {
    const verdict = validateSpeech(text);
    assert.equal(verdict.ok, false, `should fail (${rule}): ${JSON.stringify(text)}`);
    if (!verdict.ok) {
      assert.ok(
        verdict.reasons.some((r) => r.rule === rule),
        `rule ${rule} expected for ${JSON.stringify(text)}, got ${verdict.reasons.map((r) => r.rule).join(",")}`,
      );
      for (const reason of verdict.reasons) assert.ok(reason.message.length > 0);
    }
  }
});

test("empty and non-string input are rejected", () => {
  assert.deepEqual(validateSpeech("").ok, false);
  assert.deepEqual(validateSpeech("   ").ok, false);
  const number = validateSpeech(42);
  assert.equal(number.ok, false);
  if (!number.ok) assert.equal(number.reasons[0].rule, "type");
});

test("the length limit is MAX_CHARS characters, counted over the whole text", () => {
  // Seven sentences of 24 to 95 characters. Each sentence is under the per-sentence limit, so only the total counts.
  const head = Array.from({ length: 6 }, () => `${"word ".repeat(19).trim()}.`).join(" ");
  const tail = `${"ok ".repeat(8).trim()}.`;
  const exact = `${head} ${tail}`;
  assert.equal(exact.length, MAX_CHARS, "the fixture is exactly the limit");
  assert.equal(validateSpeech(exact).ok, true, "a text at the limit passes");
  const over = validateSpeech(`${exact} Done.`);
  assert.equal(over.ok, false);
  if (!over.ok) assert.ok(over.reasons.some((r) => r.rule === "length"));
});

test("more than MAX_SENTENCES sentences is rejected with a summary request", () => {
  const eight = Array.from({ length: MAX_SENTENCES }, (_, i) => `Step ${i + 1} is done.`).join(" ");
  assert.equal(validateSpeech(eight).ok, true);
  const nine = `${eight} Step nine is done.`;
  const verdict = validateSpeech(nine);
  assert.equal(verdict.ok, false);
  if (!verdict.ok) assert.ok(verdict.reasons.some((r) => r.rule === "sentence-count"));
});

test("only the two allowlisted emoji pass", () => {
  assert.equal(validateSpeech("Done \u2705.").ok, true);
  assert.equal(validateSpeech("Failed \u274C.").ok, true);
  assert.equal(validateSpeech("Warning \u26A0 here.").ok, false, "warning sign is not allowlisted");
  assert.equal(validateSpeech("Thumbs \ud83d\udc4d up.").ok, false, "thumbs up is not allowlisted");
});

test("a rejection lists each rule once, and at most six reasons", () => {
  const verdict = validateSpeech("`a` <b> {c} [d] | e \\ f # g * h _i = j @k $l ^m & n \"o\" p/q ~r");
  assert.equal(verdict.ok, false);
  if (!verdict.ok) {
    const rules = verdict.reasons.map((r) => r.rule);
    assert.equal(new Set(rules).size, rules.length);
    assert.ok(rules.length <= 6);
  }
});

test("splitSentences cuts after . ! ? runs followed by one space, and keeps the rest exact", () => {
  assert.deepEqual(splitSentences("Hi there. How are you? Fine!"), ["Hi there.", "How are you?", "Fine!"]);
  assert.deepEqual(splitSentences("3.5 is a number."), ["3.5 is a number."]);
  assert.deepEqual(splitSentences("Wait... ok."), ["Wait...", "ok."]);
  assert.deepEqual(splitSentences("No end punctuation"), ["No end punctuation"]);
  assert.deepEqual(splitSentences("Ends with a stop."), ["Ends with a stop."]);
});
