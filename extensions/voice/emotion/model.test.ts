import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { charWbNgrams, handFeatures, wordNgrams, wordTokens } from "./features.ts";
import { loadEmotionModel, parseWeights } from "./model.ts";

const here = dirname(fileURLToPath(import.meta.url));
const WEIGHTS = join(here, "weights.json");
const PARITY = join(here, "parity.json");
const TOLERANCE = 1e-4;

interface ParityRow {
  set: "test" | "gold";
  lang: string;
  label: string;
  text: string;
  probs: Record<string, number>;
}

test("feature code matches sklearn analyzers on fixed inputs", () => {
  // Output of sklearn 1.9 build_analyzer() for these inputs (char_wb 2-5, word 1-2 with WORD_TOKEN).
  assert.deepEqual(charWbNgrams("ab"), [" a", "ab", "b ", " ab", "ab ", " ab "]);
  assert.deepEqual(wordTokens("não, ok?! está bem.".toLowerCase()), ["não", ",", "ok", "?", "!", "está", "bem", "."]);
  assert.deepEqual(wordNgrams(["a", "b", "c"]), ["a", "b", "c", "a b", "b c"]);
  assert.deepEqual(handFeatures("Sorry, are you there? 3!"), [1, 1, 1, 1, 1, 0, 0, 0, 1, 5 / 25]);
  assert.equal(handFeatures("Não foi culpa minha.")[5], 1, "negation with a Portuguese word");
  assert.equal(handFeatures("Desculpa, não consegui.")[4], 1, "apology with Unicode word boundaries");
});

test("TypeScript scorer matches sklearn within 1e-4 on the 600 test and 96 gold sentences", async (t) => {
  const model = loadEmotionModel(WEIGHTS);
  const fixture = JSON.parse(readFileSync(PARITY, "utf8")) as { labels: string[]; rows: ParityRow[] };
  assert.deepEqual([...model.labels], fixture.labels);
  assert.equal(fixture.rows.filter((r) => r.set === "test").length, 600);
  assert.equal(fixture.rows.filter((r) => r.set === "gold").length, 96);

  let maxDiff = 0;
  let worst = "";
  let argmaxMismatch = 0;
  const hits = { test: 0, gold: 0 };
  const totals = { test: 0, gold: 0 };
  for (const row of fixture.rows) {
    const probs = model.probs(row.text);
    const expected = fixture.labels.map((label) => row.probs[label]);
    fixture.labels.forEach((label, k) => {
      const diff = Math.abs(probs[k] - expected[k]);
      if (diff > maxDiff) {
        maxDiff = diff;
        worst = `${row.text} [${label}]`;
      }
    });
    const best = (xs: number[]) => xs.indexOf(Math.max(...xs));
    if (best(probs) !== best(expected)) argmaxMismatch++;
    totals[row.set]++;
    if (fixture.labels[best(probs)] === row.label) hits[row.set]++;
  }
  assert.ok(maxDiff < TOLERANCE, `largest probability difference ${maxDiff} on: ${worst}`);
  assert.equal(argmaxMismatch, 0, "argmax differs from sklearn");

  const started = performance.now();
  for (const row of fixture.rows) model.probs(row.text);
  const perSentence = (performance.now() - started) / fixture.rows.length;
  t.diagnostic(`max probability difference ${maxDiff.toExponential(2)} (limit ${TOLERANCE})`);
  t.diagnostic(`accuracy vs labels: test ${(hits.test / totals.test).toFixed(4)} (${hits.test}/${totals.test}), gold ${(hits.gold / totals.gold).toFixed(4)} (${hits.gold}/${totals.gold})`);
  t.diagnostic(`speed: ${perSentence.toFixed(3)} ms per sentence over ${fixture.rows.length} sentences (warm)`);
});

test("parseWeights rejects a file that does not match the format", () => {
  const good = JSON.parse(readFileSync(WEIGHTS, "utf8")) as Record<string, unknown>;
  assert.throws(() => parseWeights({ ...good, version: 2 }), /unsupported format/);
  assert.throws(() => parseWeights({ ...good, coef: (good.coef as number[][]).slice(1) }), /coef needs one row per label/);
  assert.throws(() => parseWeights({ ...good, hand: { columns: 9 } }), /hand columns/);
  const word = good.word as { df: number[] };
  assert.throws(() => parseWeights({ ...good, word: { ...word, df: word.df.slice(1) } }), /df values/);
});
