// The emotion classifier as plain data: weights.json (exported by voice/emotion-train/scripts/export_ts.py) plus the
// feature code in features.ts. Scores one sentence to six probabilities, in the label order of the weights file.
// No dependencies. Pure except loadEmotionModel, which reads one file.
import { readFileSync } from "node:fs";
import { charWbNgrams, handFeatures, HAND_COLUMNS, tfidfEntries, wordNgrams, wordTokens, type VectorPart } from "./features.ts";

export const FORMAT = "spidair-emotion-tfidf-logreg";
export const VERSION = 1;

export interface EmotionModel {
  readonly labels: readonly string[];
  readonly source: string;
  // Probabilities for one sentence, in `labels` order. Sums to 1.
  probs(text: string): number[];
}

interface WeightsFile {
  format: string;
  version: number;
  source: string;
  labels: string[];
  n_docs: number;
  word: { ngram_range: number[]; analyzer: string; terms: string; df: number[] };
  char: { ngram_range: number[]; analyzer: string; terms: string; df: number[] };
  hand: { columns: number };
  intercept: number[];
  coef: number[][];
}

function fail(message: string): never {
  throw new Error(`emotion weights: ${message}`);
}

function isNumberArray(value: unknown): value is number[] {
  return Array.isArray(value) && value.every((v) => typeof v === "number" && Number.isFinite(v));
}

function buildPart(name: string, block: WeightsFile["word"], nDocs: number): VectorPart {
  if (typeof block.terms !== "string" || !isNumberArray(block.df)) fail(`${name} needs terms and df`);
  const terms = block.terms.split("\n");
  if (terms.length !== block.df.length) fail(`${name}: ${terms.length} terms but ${block.df.length} df values`);
  const index = new Map<string, number>();
  terms.forEach((term, column) => {
    if (index.has(term)) fail(`${name}: duplicate term at column ${column}`);
    index.set(term, column);
  });
  const idf = new Float64Array(terms.length);
  block.df.forEach((df, column) => {
    idf[column] = Math.log((nDocs + 1) / (df + 1)) + 1;
  });
  return { index, idf };
}

// Validates the parsed JSON and builds the scorer. Throws with a reason when the file does not match.
export function parseWeights(raw: unknown, source = "weights.json"): EmotionModel {
  const w = raw as Partial<WeightsFile> | null;
  if (typeof w !== "object" || w === null) fail("not an object");
  if (w.format !== FORMAT || w.version !== VERSION) fail(`unsupported format ${String(w.format)} v${String(w.version)}`);
  const labels = w.labels;
  if (!Array.isArray(labels) || labels.length < 2 || new Set(labels).size !== labels.length) fail("labels");
  if (typeof w.n_docs !== "number" || !Number.isInteger(w.n_docs) || w.n_docs < 2) fail("n_docs");
  if (!w.word || !w.char || !w.hand) fail("word, char and hand blocks are required");
  if (w.hand.columns !== HAND_COLUMNS) fail(`hand columns must be ${HAND_COLUMNS}`);
  if (!isNumberArray(w.intercept) || w.intercept.length !== labels.length) fail("intercept length");
  if (!Array.isArray(w.coef) || w.coef.length !== labels.length) fail("coef needs one row per label");

  const word = buildPart("word", w.word, w.n_docs);
  const char = buildPart("char", w.char, w.n_docs);
  const columns = word.idf.length + char.idf.length + HAND_COLUMNS;
  const coef = w.coef.map((row, k) => {
    if (!isNumberArray(row) || row.length !== columns) fail(`coef row ${k} must have ${columns} numbers`);
    return Float64Array.from(row);
  });
  const intercept = Float64Array.from(w.intercept);
  const charOffset = word.idf.length;
  const handOffset = charOffset + char.idf.length;
  const sourceName = typeof w.source === "string" ? w.source : source;
  const labelList = [...labels];

  return {
    labels: labelList,
    source: sourceName,
    probs(text: string): number[] {
      const lower = text.toLowerCase();
      const entries: Array<[number, number]> = tfidfEntries(wordNgrams(wordTokens(lower)), word);
      for (const [column, value] of tfidfEntries(charWbNgrams(lower), char)) entries.push([column + charOffset, value]);
      handFeatures(text).forEach((value, i) => entries.push([handOffset + i, value]));

      const logits = new Float64Array(labelList.length);
      for (let k = 0; k < logits.length; k++) {
        let z = intercept[k];
        const row = coef[k];
        for (const [column, value] of entries) z += row[column] * value;
        logits[k] = z;
      }
      // Softmax with the maximum subtracted first, as scipy and sklearn do.
      let top = -Infinity;
      for (const z of logits) if (z > top) top = z;
      const out: number[] = [];
      let total = 0;
      for (const z of logits) {
        const e = Math.exp(z - top);
        out.push(e);
        total += e;
      }
      return out.map((e) => e / total);
    },
  };
}

export function loadEmotionModel(path: string): EmotionModel {
  const text = readFileSync(path, "utf8");
  return parseWeights(JSON.parse(text), path);
}
