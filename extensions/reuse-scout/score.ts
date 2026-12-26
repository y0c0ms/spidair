// Deterministic scoring of one candidate against one part. Pure: the clock is passed in.
import type { Candidate, PartSpec, ScoredCandidate } from "./types.ts";
import { licenseAllowed } from "./policy.ts";

const DAY_MS = 86_400_000;
const STOPWORDS = new Set([
  "the", "and", "for", "with", "from", "that", "this", "into", "your", "our",
  "use", "uses", "using", "part", "one", "each", "must",
]);

// Lowercase tokens of text: length >= 3, minus stopwords, deduplicated, in order.
function tokensOf(text: string): string[] {
  const out: string[] = [];
  for (const t of text.toLowerCase().split(/[^a-z0-9]+/)) {
    if (t.length >= 3 && !STOPWORDS.has(t) && !out.includes(t)) out.push(t);
  }
  return out;
}

// Lowercase keywords of name + role: tokens of length >= 3, minus stopwords, deduplicated.
export function keywordsOf(part: PartSpec): string[] {
  return tokensOf(`${part.name} ${part.role}`);
}

// Keywords of the part's name: what the part is called. Used for fit and for the registry and GitHub queries.
export function nameKeywordsOf(part: PartSpec): string[] {
  return tokensOf(part.name);
}

// Keywords of the part's role that the name does not already have. Role words dilute fit, so they count less.
export function roleKeywordsOf(part: PartSpec): string[] {
  const name = new Set(nameKeywordsOf(part));
  return tokensOf(part.role).filter((k) => !name.has(k));
}

// A keyword matches when a word of the text starts with its first 5 characters (a stem match),
// or equals it when it is shorter than 5 characters.
function keywordMatches(keyword: string, words: string[]): boolean {
  if (keyword.length < 5) return words.includes(keyword);
  const stem = keyword.slice(0, 5);
  return words.some((w) => w.startsWith(stem));
}

function share(keywords: string[], words: string[]): number {
  if (keywords.length === 0) return 0;
  return keywords.filter((k) => keywordMatches(k, words)).length / keywords.length;
}

/** Fit 0..1: 0.7 * share of name keywords + 0.3 * share of role keywords (role alone when the name has no keywords). */
export function fitOf(c: Candidate, part: PartSpec): number {
  const words = `${c.name} ${c.description ?? ""}`
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean);
  const nameKw = nameKeywordsOf(part);
  const roleKw = roleKeywordsOf(part);
  const roleShare = share(roleKw, words);
  const fit = nameKw.length > 0 ? 0.7 * share(nameKw, words) + 0.3 * roleShare : roleShare;
  return Math.round(fit * 100) / 100;
}

export function scoreCandidate(
  c: Candidate,
  part: PartSpec,
  ctx: { allow: readonly string[]; now: number },
): ScoredCandidate {
  const licenseOk = licenseAllowed(c.license, ctx.allow);
  const maintained = isMaintained(c.lastRelease, ctx.now);
  const reasons: string[] = [];

  const unusable =
    !c.verified || c.dropReason !== undefined || c.archived === true || !licenseOk;
  if (!c.verified) reasons.push("not verified");
  if (c.dropReason !== undefined) reasons.push(`dropped: ${c.dropReason}`);
  if (c.archived === true) reasons.push("archived");
  if (!licenseOk) reasons.push(`license not allowed: ${c.license ?? "unknown"}`);

  if (unusable) {
    return { ...c, score: 0, fit: 0, maintained, licenseOk, reasons };
  }

  const fit = fitOf(c, part);

  const popularity = Math.min(
    1,
    Math.max(Math.log10(1 + (c.stars ?? 0)) / 4, Math.log10(1 + (c.downloads ?? 0)) / 7),
  );
  const forkScore = c.fork === true ? 0 : 1;
  const raw =
    0.45 * fit + 0.2 * (maintained ? 1 : 0) + 0.25 * popularity + 0.1 * forkScore;
  const score = Math.round(raw * 1000) / 1000;

  if (c.named === true) reasons.push("named by the caller, verified live");
  reasons.push(`license ${c.license}`);
  if (c.lastRelease !== undefined) {
    const day = c.lastRelease.slice(0, 10);
    reasons.push(maintained ? `last release ${day}` : `stale: last release ${day}`);
  }
  reasons.push(`fit ${fit.toFixed(2)}`);
  if (c.fork === true) reasons.push("fork");

  return { ...c, score, fit, maintained, licenseOk, reasons };
}

function isMaintained(lastRelease: string | undefined, now: number): boolean {
  if (lastRelease === undefined) return false;
  const t = Date.parse(lastRelease);
  if (Number.isNaN(t)) return false;
  return now - t <= 365 * DAY_MS;
}
