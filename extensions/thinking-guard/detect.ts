// Loop detection for streamed thinking text. Pure functions and a small watcher.
// No Pi imports here, so tests can load this file directly. The sentence and cycle rule is shared with loop-guard (repetition.ts).
import { findSentenceLoop, type RepeatFinding } from "../_shared/repetition.ts";

// Only the tail is ever inspected. Rules use at most the last TAIL_CHARS characters.
export const TAIL_CHARS = 6000;

// Rule 1: a block of at least BLOCK_MIN_CHARS repeats BLOCK_REPEATS times in a row at the tail.
export const BLOCK_MIN_CHARS = 40;
export const BLOCK_REPEATS = 4;

// Rule 2: one sentence (at least SENTENCE_MIN_CHARS long) appears SENTENCE_REPEATS times in the last SENTENCE_WINDOW.
export const SENTENCE_WINDOW = 4000;
export const SENTENCE_MIN_CHARS = 24;
export const SENTENCE_REPEATS = 6;

// Rule 3 (repetition.ts): the last sentence repeats 4 times in the last 40 sentences, or a cycle of 2..4 sentences repeats 3 times at the tail.
// Rule 4: unique word 5-gram ratio over the last NGRAM_WINDOW characters is below the threshold.
export const NGRAM_WINDOW = 3000;
export const NGRAM_SIZE = 5;
export const DEFAULT_UNIQUE_NGRAM_RATIO = 0.3;

export interface LoopOptions {
  uniqueNgramRatio?: number;
}

export type LoopReport =
  | { kind: "block"; period: number }
  | { kind: "sentence"; count: number }
  | { kind: "repeat"; finding: RepeatFinding }
  | { kind: "ngram"; ratio: number };

// Short human text for notices.
export function describeLoop(r: LoopReport): string {
  if (r.kind === "block") return `a ${r.period}-character block repeats at the end`;
  if (r.kind === "sentence") return `one sentence repeats ${r.count} times`;
  if (r.kind === "repeat") {
    if (r.finding.kind === "cycle") return `a cycle of ${r.finding.text.split(" | ").length} sentences repeats ${r.finding.count} times at the end`;
    return `one sentence repeats ${r.finding.count} times in the recent text`;
  }
  return `low word 5-gram variety (${Math.round(r.ratio * 100)}% unique)`;
}

// Runs the three rules on the tail of `text`. Returns the first rule that fires, or null.
export function detectLoop(text: string, opts: LoopOptions = {}): LoopReport | null {
  const tail = text.length > TAIL_CHARS ? text.slice(-TAIL_CHARS) : text;
  const block = findBlockRepeat(tail);
  if (block) return block;
  const sentence = findSentenceRepeat(tail.length > SENTENCE_WINDOW ? tail.slice(-SENTENCE_WINDOW) : tail);
  if (sentence) return sentence;
  const repeat = findSentenceLoop(tail);
  if (repeat) return { kind: "repeat", finding: repeat };
  return findLowNgramRatio(tail, opts.uniqueNgramRatio ?? DEFAULT_UNIQUE_NGRAM_RATIO);
}

// The last 4p characters are periodic with period p when t[j] === t[j - p] for every j in the last 3p characters.
// Each candidate period stops at its first mismatch, so the common case costs one comparison per period.
export function findBlockRepeat(t: string): LoopReport | null {
  const n = t.length;
  const maxPeriod = Math.floor(n / BLOCK_REPEATS);
  for (let p = BLOCK_MIN_CHARS; p <= maxPeriod; p++) {
    let periodic = true;
    const stop = n - (BLOCK_REPEATS - 1) * p;
    for (let j = n - 1; j >= stop; j--) {
      if (t.charCodeAt(j) !== t.charCodeAt(j - p)) {
        periodic = false;
        break;
      }
    }
    if (periodic) return { kind: "block", period: p };
  }
  return null;
}

export function findSentenceRepeat(t: string): LoopReport | null {
  const counts = new Map<string, number>();
  for (const raw of t.split(/[.!?\n]+/)) {
    const s = raw.replace(/\s+/g, " ").trim();
    if (s.length < SENTENCE_MIN_CHARS) continue;
    const count = (counts.get(s) ?? 0) + 1;
    if (count >= SENTENCE_REPEATS) return { kind: "sentence", count };
    counts.set(s, count);
  }
  return null;
}

export function findLowNgramRatio(t: string, minRatio: number): LoopReport | null {
  if (t.length < NGRAM_WINDOW) return null;
  const words = t.slice(-NGRAM_WINDOW).toLowerCase().split(/\s+/).filter(Boolean);
  const total = words.length - NGRAM_SIZE + 1;
  if (total <= 0) return null;
  const seen = new Set<string>();
  for (let i = 0; i < total; i++) seen.add(words.slice(i, i + NGRAM_SIZE).join(" "));
  const ratio = seen.size / total;
  return ratio < minRatio ? { kind: "ngram", ratio } : null;
}

// Feeds thinking chunks and runs detectLoop at most once per `every` new characters.
export class LoopWatch {
  private readonly every: number;
  private readonly opts: LoopOptions;
  private tail = "";
  private seen = 0;
  private checkedAt = 0;

  constructor(every: number, opts: LoopOptions = {}) {
    this.every = every;
    this.opts = opts;
  }

  push(chunk: string): LoopReport | null {
    if (chunk.length === 0) return null;
    this.tail += chunk;
    this.seen += chunk.length;
    if (this.tail.length > 2 * TAIL_CHARS) this.tail = this.tail.slice(-TAIL_CHARS);
    if (this.seen - this.checkedAt < this.every) return null;
    this.checkedAt = this.seen;
    return detectLoop(this.tail, this.opts);
  }
}
