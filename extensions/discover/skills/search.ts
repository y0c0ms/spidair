// Keyword search over the skills catalog. Pure: buildIndex once, then search per query with BM25.
// Name matches count more than path or description. Preferred sources rank first. Stars add a small log-scaled bonus.
import type { SkillEntry } from "./types.ts";

export interface SearchOptions {
  limit?: number;
  preferredSources?: readonly string[];
}

export interface SearchHit {
  entry: SkillEntry;
  score: number;
  reasons: string[];
}

type Field = "name" | "path" | "description";
const FIELDS: Field[] = ["name", "path", "description"];
const FIELD_WEIGHT: Record<Field, number> = { name: 3, path: 1, description: 1 };
const K1 = 1.2;
const B = 0.75;
const STAR_WEIGHT = 0.25;
const DEFAULT_LIMIT = 10;
// A Set, not a Record: membership of arbitrary words must not hit prototype keys such as "constructor".
const STOPWORDS = new Set([
  "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "for", "from", "how", "in", "is", "it",
  "of", "on", "or", "the", "this", "to", "use", "when", "with", "you", "your", "via",
]);

// Lower-case words of two or more letters or digits. A trailing "s" is dropped from longer words,
// so "pdfs" matches "pdf". The same rule applies to the index and the query.
export function tokenize(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? []) {
    if (raw.length < 2 || STOPWORDS.has(raw)) continue;
    out.push(raw.length > 3 && raw.endsWith("s") ? raw.slice(0, -1) : raw);
  }
  return out;
}

interface Doc {
  entry: SkillEntry;
  length: number;
  fields: Record<Field, Set<string>>;
}

interface Posting {
  doc: number;
  tf: number;
}

export interface SearchIndex {
  docs: Doc[];
  postings: Map<string, Posting[]>;
  avgLength: number;
}

// Indexes name, folder path and description. The SKILL.md file name is not indexed.
export function buildIndex(entries: readonly SkillEntry[]): SearchIndex {
  const docs: Doc[] = [];
  const postings = new Map<string, Posting[]>();
  let total = 0;
  entries.forEach((entry, i) => {
    const words: Record<Field, string[]> = {
      name: tokenize(entry.name),
      path: tokenize(entry.path.replace(/(^|\/)SKILL\.md$/, "")),
      description: tokenize(entry.description),
    };
    const fields = { name: new Set<string>(), path: new Set<string>(), description: new Set<string>() };
    const tf = new Map<string, number>();
    let length = 0;
    for (const f of FIELDS) {
      for (const t of words[f]) {
        fields[f].add(t);
        tf.set(t, (tf.get(t) ?? 0) + FIELD_WEIGHT[f]);
      }
      length += words[f].length * FIELD_WEIGHT[f];
    }
    docs.push({ entry, length, fields });
    total += length;
    for (const [term, weight] of tf) {
      const list = postings.get(term);
      if (list) list.push({ doc: i, tf: weight });
      else postings.set(term, [{ doc: i, tf: weight }]);
    }
  });
  return { docs, postings, avgLength: docs.length ? total / docs.length : 0 };
}

// Ranks the entries that match at least one query word. Returns the top `limit` hits.
export function search(index: SearchIndex, query: string, opts: SearchOptions = {}): SearchHit[] {
  const terms = [...new Set(tokenize(query))];
  if (terms.length === 0) return [];
  const n = index.docs.length;
  const scores = new Map<number, number>();
  for (const term of terms) {
    const list = index.postings.get(term);
    if (!list) continue;
    const idf = Math.log(1 + (n - list.length + 0.5) / (list.length + 0.5));
    for (const p of list) {
      const norm = K1 * (1 - B + (B * index.docs[p.doc].length) / (index.avgLength || 1));
      const part = (idf * p.tf * (K1 + 1)) / (p.tf + norm);
      scores.set(p.doc, (scores.get(p.doc) ?? 0) + part);
    }
  }
  const preferred = new Set((opts.preferredSources ?? []).map((s) => s.toLowerCase()));
  const hits = [...scores].map(([doc, relevance]) => {
    const d = index.docs[doc];
    const pref = preferred.has(d.entry.sourceRepo.toLowerCase());
    const score = relevance + STAR_WEIGHT * Math.log10(1 + d.entry.stars);
    return { doc, score, pref };
  });
  hits.sort(
    (a, b) =>
      Number(b.pref) - Number(a.pref) ||
      b.score - a.score ||
      index.docs[a.doc].entry.id.localeCompare(index.docs[b.doc].entry.id),
  );
  return hits.slice(0, opts.limit ?? DEFAULT_LIMIT).map((h) => {
    const d = index.docs[h.doc];
    return { entry: d.entry, score: Math.round(h.score * 1000) / 1000, reasons: reasonsFor(d, terms, h.pref) };
  });
}

function reasonsFor(d: Doc, terms: string[], preferred: boolean): string[] {
  const out: string[] = [];
  for (const f of FIELDS) {
    const matched = terms.filter((t) => d.fields[f].has(t));
    if (matched.length) out.push(`${f}: ${matched.join(", ")}`);
  }
  if (preferred) out.push(`preferred source ${d.entry.sourceRepo}`);
  if (d.entry.stars > 0) out.push(`${d.entry.stars} stars`);
  return out;
}
