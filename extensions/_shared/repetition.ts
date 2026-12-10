// Repetition in model text. Pure, no Pi imports. loop-guard watches assistant text as it streams (TextLoopWatch, every rule).
// thinking-guard checks its thinking tail with the sentence rules (findSentenceLoop).
//
// Sentence rules, over the last SENTENCE_WINDOW sentences of at least SENTENCE_MIN_CHARS characters (whitespace collapsed,
// compared lowercase). A finding is current: it must end the text, so a repeat that has already stopped is not a loop.
//   - the last sentence appears `repeats` times in the window (SENTENCE_REPEATS = 4);
//   - the last CYCLE_REPEATS (3) repeats of a cycle of CYCLE_MIN_LEN..CYCLE_MAX_LEN (2..4) sentences.
// Chunk rule, over prose only (TextLoopWatch leaves out code blocks and table rows): a CHUNK_CHARS (50) character chunk
// occurs `repeats` times (CHUNK_REPEATS = 10). Its last `repeats` occurrences average at most CHUNK_MAX_AVG_GAP (250)
// characters apart, the last one is near the end, and the text between them has at most half as many distinct stretches
// as occurrences. A list of distinct items with a shared prefix has a distinct stretch per item, so it does not pass.
// Chunks with fewer than CHUNK_MIN_WORD_CHARS letters or digits (rules, dividers) are not counted.

export const SENTENCE_MIN_CHARS = 25;
export const SENTENCE_WINDOW = 40;
export const SENTENCE_REPEATS = 4;
export const CYCLE_MIN_LEN = 2;
export const CYCLE_MAX_LEN = 4;
export const CYCLE_REPEATS = 3;
export const CHUNK_CHARS = 50;
export const CHUNK_REPEATS = 10;
export const CHUNK_MAX_AVG_GAP = 5 * CHUNK_CHARS;
const CHUNK_MIN_WORD_CHARS = 10;
export const TEXT_TAIL_CHARS = 6000;
export const TEXT_CHECK_EVERY = 500;

export interface RepeatFinding {
  kind: "sentence" | "cycle" | "chunk";
  /** The repeated sentence, the cycle's sentences joined by " | ", or the repeated chunk. */
  text: string;
  /** The sentence count in the window, the cycle repeats, or the chunk occurrences. */
  count: number;
}

/** Complete sentences of at least SENTENCE_MIN_CHARS characters. A last piece with no end mark yet is still streaming, so it is left out. */
export function splitSentences(text: string): string[] {
  const pieces = text.split(/(?<=[.!?])\s+|\n+/);
  if (!/[.!?\s]$/.test(text)) pieces.pop();
  return pieces.map((s) => s.replace(/\s+/g, " ").trim()).filter((s) => s.length >= SENTENCE_MIN_CHARS);
}

// A cycle of one repeated sentence is a sentence repeat, which the sentence rule reports.
function isCycle(keys: string[], len: number): boolean {
  if (new Set(keys.slice(0, len)).size < 2) return false;
  for (let i = 0; i + len < keys.length; i++) if (keys[i] !== keys[i + len]) return false;
  return true;
}

export function findSentenceLoop(text: string, repeats = SENTENCE_REPEATS): RepeatFinding | null {
  const sentences = splitSentences(text).slice(-SENTENCE_WINDOW);
  const keys = sentences.map((s) => s.toLowerCase());
  for (let len = CYCLE_MIN_LEN; len <= CYCLE_MAX_LEN; len++) {
    const span = CYCLE_REPEATS * len;
    if (keys.length < span) break;
    if (isCycle(keys.slice(-span), len)) return { kind: "cycle", text: sentences.slice(-len).join(" | "), count: CYCLE_REPEATS };
  }
  if (keys.length === 0) return null;
  const last = keys[keys.length - 1];
  const count = keys.filter((k) => k === last).length;
  return count >= repeats ? { kind: "sentence", text: sentences[sentences.length - 1], count } : null;
}

function hasWords(chunk: string): boolean {
  return (chunk.match(/[A-Za-z0-9]/g)?.length ?? 0) >= CHUNK_MIN_WORD_CHARS;
}

export function findChunkLoop(prose: string, repeats = CHUNK_REPEATS): RepeatFinding | null {
  const starts = new Map<string, number[]>();
  for (let at = 0; at + CHUNK_CHARS <= prose.length; at++) {
    const chunk = prose.slice(at, at + CHUNK_CHARS);
    if (!hasWords(chunk)) continue;
    const list = starts.get(chunk);
    if (list) list.push(at);
    else starts.set(chunk, [at]);
  }
  for (const [chunk, at] of starts) {
    if (at.length < repeats) continue;
    const recent = at.slice(-repeats);
    const last = recent[recent.length - 1];
    if ((last - recent[0]) / repeats > CHUNK_MAX_AVG_GAP) continue;
    if (prose.length - last > CHUNK_MAX_AVG_GAP + CHUNK_CHARS) continue;
    const stretches = new Set<string>();
    for (let i = 0; i + 1 < recent.length; i++) stretches.add(prose.slice(recent[i], recent[i + 1]));
    if (stretches.size <= repeats / 2) return { kind: "chunk", text: chunk, count: at.length };
  }
  return null;
}

/**
 * Keeps the prose of a streamed text and drops fenced code blocks and table rows. A line is decided by its first three
 * non-space characters (or its newline), so a long line streams through without waiting for its end.
 */
export class ProseFilter {
  private inFence = false;
  private line: "undecided" | "keep" | "skip" = "undecided";
  private head = "";

  push(delta: string): string {
    let out = "";
    for (const c of delta) {
      if (this.line === "skip") {
        if (c === "\n") this.line = "undecided";
        continue;
      }
      if (this.line === "keep") {
        out += c;
        if (c === "\n") this.line = "undecided";
        continue;
      }
      this.head += c;
      if (c !== "\n" && this.head.trimStart().length < 3) continue;
      const keep = this.decide(this.head);
      if (keep) out += this.head;
      this.line = c === "\n" ? "undecided" : keep ? "keep" : "skip";
      this.head = "";
    }
    return out;
  }

  private decide(head: string): boolean {
    const t = head.trimStart();
    if (this.inFence) {
      if (t.startsWith("```")) this.inFence = false;
      return false;
    }
    if (t.startsWith("```")) {
      this.inFence = true;
      return false;
    }
    return !t.startsWith("|");
  }
}

/** One streamed text. push() returns a finding when the text, at a check, ends in a repeat. */
export class TextLoopWatch {
  private readonly filter = new ProseFilter();
  private prose = "";
  private sinceCheck = 0;

  push(delta: string, opts: { chunkRepeats: number; sentenceRepeats: number }): RepeatFinding | null {
    const kept = this.filter.push(delta);
    if (kept === "") return null;
    this.prose += kept;
    if (this.prose.length > 2 * TEXT_TAIL_CHARS) this.prose = this.prose.slice(-TEXT_TAIL_CHARS);
    this.sinceCheck += kept.length;
    if (this.sinceCheck < TEXT_CHECK_EVERY) return null;
    this.sinceCheck = 0;
    const tail = this.prose.slice(-TEXT_TAIL_CHARS);
    return findSentenceLoop(tail, opts.sentenceRepeats) ?? findChunkLoop(tail, opts.chunkRepeats);
  }
}
