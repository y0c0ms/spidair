import assert from "node:assert/strict";
import { test } from "node:test";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { handleSay, SAY_DESCRIPTION, SAY_GUIDELINE, SAY_PARAMS, type Classified, type SayDeps } from "./say.ts";
import type { Utterance } from "./speaker.ts";
import { loadTable, type Label } from "./table.ts";

const here = dirname(fileURLToPath(import.meta.url));
const TABLE = loadTable(join(here, "..", "..", "voice", "studio", "emotion-table.json"));

function deps(overrides: Partial<SayDeps> = {}): { deps: SayDeps; queued: Utterance[][]; classified: string[] } {
  const queued: Utterance[][] = [];
  const classified: string[] = [];
  const base: SayDeps = {
    table: TABLE,
    soxAvailable: true,
    muted: false,
    missing: () => [],
    classify: (sentence): Classified | null => {
      classified.push(sentence);
      return { label: "warm", confidence: 0.9 };
    },
    enqueue: (utterances) => {
      queued.push(utterances);
    },
  };
  return { deps: { ...base, ...overrides }, queued, classified };
}

test("accepted text is queued sentence by sentence, unchanged, with the classifier's emotion", () => {
  const { deps: d, queued } = deps();
  const outcome = handleSay({ text: "Build passed. Tests are green." }, d);
  assert.equal(outcome.isError, false);
  assert.equal(queued.length, 1);
  assert.deepEqual(
    queued[0].map((u) => u.text),
    ["Build passed.", "Tests are green."],
  );
  assert.deepEqual(
    queued[0].map((u) => u.label),
    ["warm", "warm"],
  );
  assert.equal(outcome.sentences, 2);
  assert.equal(outcome.words, 5);
});

test("the result tells the model the word count and labels, and does not echo the text", () => {
  const { deps: d } = deps();
  const text = "The migration finished cleanly and every table matches the schema we agreed on yesterday.";
  const outcome = handleSay({ text }, d);
  assert.match(outcome.text, /^Queued for speech: 14 words in 1 sentence \(warm\)\.$/);
  assert.equal(outcome.text.includes("migration"), false, "the words are not echoed");
});

test("a model-chosen emotion overrides the classifier for every sentence", () => {
  const { deps: d, queued, classified } = deps();
  handleSay({ text: "Bad news. Keep going.", emotion: "concerned" }, d);
  assert.deepEqual(
    queued[0].map((u) => u.label),
    ["concerned", "concerned"],
  );
  assert.deepEqual(classified, [], "the classifier is not asked when the emotion is given");
});

test("a rejected text is not queued, and the reasons say how to fix it", () => {
  const { deps: d, queued } = deps();
  const outcome = handleSay({ text: "Run `npm test` and see https://example.com." }, d);
  assert.equal(outcome.isError, true);
  assert.equal(queued.length, 0, "nothing reaches the speaker");
  assert.match(outcome.text, /^Not spoken: /);
  assert.match(outcome.text, /backtick/);
  assert.match(outcome.text, /call say again/);
});

test("when the classifier is unavailable the sentences are neutral and the result says so", () => {
  const { deps: d, queued } = deps({ classify: () => null });
  const outcome = handleSay({ text: "Plain update." }, d);
  assert.deepEqual(
    queued[0].map((u) => u.label),
    ["neutral"],
  );
  assert.match(outcome.text, /classifier unavailable, so neutral was used/);
});

test("without sox the result says the effects were skipped", () => {
  const { deps: d, queued } = deps({ soxAvailable: false });
  const outcome = handleSay({ text: "Is it done?", emotion: "curious" }, d);
  assert.equal(queued[0][0].params.gain_db, 0, "sox passes are dropped without sox");
  assert.match(outcome.text, /sox is missing/);
});

test("when muted nothing is queued and the result still reports the words", () => {
  const { deps: d, queued } = deps({ muted: true });
  const outcome = handleSay({ text: "Quiet update here." }, d);
  assert.equal(queued.length, 0);
  assert.equal(outcome.isError, false);
  assert.match(outcome.text, /Voice is muted, nothing played: 3 words in 1 sentence\./);
});

test("missing requirements are an error and nothing is queued", () => {
  const { deps: d, queued } = deps({ missing: () => ["Piper not found at /x"] });
  const outcome = handleSay({ text: "Hello there." }, d);
  assert.equal(outcome.isError, true);
  assert.equal(queued.length, 0);
  assert.match(outcome.text, /Voice cannot speak: Piper not found at \/x\./);
});

test("the tool schema is strict: no extra keys, a bounded text, and only the six labels", () => {
  assert.equal(SAY_PARAMS.additionalProperties, false);
  assert.equal(SAY_PARAMS.properties.text.minLength, 1);
  assert.equal(SAY_PARAMS.properties.text.maxLength, 600);
  assert.deepEqual([...SAY_PARAMS.required], ["text"]);
  const labels = SAY_PARAMS.properties.emotion.anyOf
    ? SAY_PARAMS.properties.emotion.anyOf.map((o: { const: string }) => o.const)
    : SAY_PARAMS.properties.emotion.enum;
  assert.deepEqual([...labels].sort(), ["apologetic", "concerned", "curious", "excited", "neutral", "warm"]);
});

test("the tool description and the prompt line are short", () => {
  assert.ok(SAY_DESCRIPTION.split(/\s+/).length < 40, "tool description under 40 words");
  const tokens = Math.ceil((SAY_DESCRIPTION.length + SAY_GUIDELINE.length) / 3.9);
  assert.ok(tokens < 120, `prompt addition about ${tokens} tokens`);
});
