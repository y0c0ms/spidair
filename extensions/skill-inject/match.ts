// Skill matching for skill-inject. Pure: no Pi imports, so the tests load it directly.
// BM25 over name (weight 3), triggers (2) and description (1), with k1 1.2 and b 0.75, as in the research prototype
// (skills/proto/retrieval.mjs). The score is absolute, not normalized, so the threshold is a BM25 score.

export const THRESHOLD = 8;
export const MAX_TOKENS = 1200;
export const CHARS_PER_TOKEN = 3.9; // The repo convention. An estimate, not a tokenizer.
export const MAX_CHARS = Math.floor(MAX_TOKENS * CHARS_PER_TOKEN);

const K1 = 1.2;
const B = 0.75;
const FIELD_WEIGHT = { name: 3, triggers: 2, description: 1 };
const STOP = new Set(
  "a an and are as at be by can do for from how in is it of on or the this to use when with you your via i me my we our its that these those not no so if then than just please into over about which what should could would need want new".split(" "),
);

export interface SkillDoc {
  name: string;
  description: string;
  triggers: readonly string[];
}

export interface Hit {
  name: string;
  score: number;
}

export function estimateTokens(chars: number): number {
  return Math.ceil(chars / CHARS_PER_TOKEN);
}

export function tokenize(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.toLowerCase().match(/[a-z0-9]+/g) ?? []) {
    if (raw.length < 2 || STOP.has(raw)) continue;
    out.push(raw.length > 3 && raw.endsWith("s") && !raw.endsWith("ss") ? raw.slice(0, -1) : raw);
  }
  return out;
}

interface Doc {
  name: string;
  tf: Map<string, number>;
  len: number;
}

export interface Index {
  docs: Doc[];
  postings: Map<string, [number, number][]>;
  avg: number;
  n: number;
}

export function buildIndex(skills: readonly SkillDoc[]): Index {
  const docs: Doc[] = skills.map((skill) => {
    const tf = new Map<string, number>();
    let len = 0;
    const fields: [string, number][] = [
      [skill.name, FIELD_WEIGHT.name],
      [skill.triggers.join(" "), FIELD_WEIGHT.triggers],
      [skill.description, FIELD_WEIGHT.description],
    ];
    for (const [text, weight] of fields) {
      for (const term of tokenize(text)) {
        tf.set(term, (tf.get(term) ?? 0) + weight);
        len += weight;
      }
    }
    return { name: skill.name, tf, len };
  });
  const avg = docs.reduce((sum, doc) => sum + doc.len, 0) / (docs.length || 1);
  const postings = new Map<string, [number, number][]>();
  docs.forEach((doc, i) => {
    for (const [term, weight] of doc.tf) {
      const list = postings.get(term) ?? [];
      list.push([i, weight]);
      postings.set(term, list);
    }
  });
  return { docs, postings, avg, n: docs.length };
}

/** The skills with a positive score for the query, best first. */
export function search(index: Index, query: string): Hit[] {
  const scores = new Float64Array(index.n);
  for (const term of new Set(tokenize(query))) {
    const list = index.postings.get(term);
    if (list === undefined) continue;
    const idf = Math.log(1 + (index.n - list.length + 0.5) / (list.length + 0.5));
    for (const [i, weight] of list) {
      const norm = K1 * (1 - B + (B * index.docs[i].len) / index.avg);
      scores[i] += idf * ((weight * (K1 + 1)) / (weight + norm));
    }
  }
  const hits: Hit[] = [];
  for (let i = 0; i < index.n; i++) if (scores[i] > 0) hits.push({ name: index.docs[i].name, score: scores[i] });
  return hits.sort((a, b) => b.score - a.score);
}

/** The top hit when its score reaches the threshold, else undefined. */
export function topAboveThreshold(hits: readonly Hit[], threshold = THRESHOLD): Hit | undefined {
  const top = hits[0];
  return top !== undefined && top.score >= threshold ? top : undefined;
}

/** Removes a leading YAML frontmatter block. */
export function stripFrontmatter(text: string): string {
  return text.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n?/, "");
}

/**
 * The triggers of a SKILL.md: an inline list on a `triggers:` line of the frontmatter, for example
 * triggers: ["kubectl", "deploy"]. Skills without the line have none.
 */
export function parseTriggers(text: string): string[] {
  const front = text.match(/^---\r?\n([\s\S]*?)\r?\n---/)?.[1] ?? "";
  const line = front.split(/\r?\n/).find((l) => /^triggers:/.test(l));
  if (line === undefined) return [];
  return [...line.matchAll(/"([^"]+)"|'([^']+)'/g)].map((m) => m[1] ?? m[2]);
}

/**
 * Caps the text at MAX_TOKENS (chars / CHARS_PER_TOKEN). A cut text ends with a line that gives the full path.
 * The cap counts the header too, so the whole injection stays under the limit.
 */
export function capText(text: string, path: string, maxChars = MAX_CHARS): string {
  if (text.length <= maxChars) return text;
  const footer = `\n[cut at ${MAX_TOKENS} tokens. Full file: ${path}]`;
  const room = maxChars - footer.length;
  let cut = text.slice(0, room);
  const lastBreak = cut.lastIndexOf("\n");
  if (lastBreak > room / 2) cut = cut.slice(0, lastBreak);
  return cut + footer;
}
