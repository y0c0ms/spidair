// reuse_scout pipeline: per part, cache lookup, then registry, GitHub and Gemini candidates, scoring and verdict.
// Across parts: the WRITE rule, then the markdown report. Never throws: any failure becomes a short text.
import { geminiAnswer, resolveAgentDir } from "../gemini-search/index.ts";
import { cacheGet, cacheKey, cachePut } from "./cache.ts";
import { renderReport, splitInstruction } from "./render.ts";
import { DEFAULT_ALLOW } from "./policy.ts";
import { keywordsOf, nameKeywordsOf, scoreCandidate } from "./score.ts";
import { dedupeKey, searchGithub, verifyGithub } from "./sources/github.ts";
import { geminiRepoHints } from "./sources/gemini.ts";
import type { RepoHintDeps } from "./sources/gemini.ts";
import { lookupPypi, registryCandidates, verifyRegistryCandidate } from "./sources/registries.ts";
import type { RegistryDeps } from "./sources/registries.ts";
import type { Candidate, Clock, Fetch, GhRunner, PartResult, PartSpec, ScoutRequest } from "./types.ts";
import { decide, enforceWrite } from "./verdict.ts";

export interface ReuseScoutDeps {
  agentDir?: string;
  now?: Clock;
  fetch?: Fetch;
  gh?: GhRunner;
  sleep?: (ms: number) => Promise<void>;
  ask?: RepoHintDeps["ask"];
}

const MAX_PARTS = 6;
const PART_CONCURRENCY = 3;
const GITHUB_WORDS = 8;
const GITHUB_VERIFY_CAP = 8;
const PYPI_CAP = 5;
const GEMINI_TIMEOUT_MS = 120_000;
const NAMED_CAP = 8;

class ScoutAborted extends Error {}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new ScoutAborted("aborted");
}

/** Registry and GitHub query: the part's name keywords (first 4) and the stack word. Role words stay out of it. */
export function nameQuery(part: PartSpec, stack: string): string {
  const named = nameKeywordsOf(part);
  const words = (named.length > 0 ? named : keywordsOf(part)).slice(0, 4);
  return [...words, stack].filter(Boolean).join(" ");
}

/** The first `words` words of the text, for GitHub search (which matches poorly on long queries). */
function shortQuery(text: string, words = GITHUB_WORDS): string {
  return text.split(/\s+/).filter(Boolean).slice(0, words).join(" ");
}

function isLookupFailure(c: Candidate): boolean {
  return c.dropReason?.startsWith("lookup failed") === true;
}

/**
 * One candidate per dedupeKey. When a named candidate and a search hit share a key, the named one's fields are kept
 * and named stays true: the search hit never overwrites it. Otherwise the first one wins.
 */
export function uniqueCandidates(list: Candidate[]): Candidate[] {
  const byKey = new Map<string, number>();
  const out: Candidate[] = [];
  for (const c of list) {
    const key = dedupeKey(c);
    const at = byKey.get(key);
    if (at === undefined) {
      byKey.set(key, out.length);
      out.push(c);
    } else if (c.named === true && out[at]?.named !== true) {
      out[at] = { ...c, named: true };
    }
  }
  return out;
}

/** The caller's names for a part: trimmed, empty dropped, case-insensitive duplicates dropped, at most NAMED_CAP. */
export function namedNamesOf(part: PartSpec): string[] {
  const trimmed = (part.candidates ?? []).map((s) => s.trim()).filter((s) => s.length > 0);
  return uniqueStrings(trimmed).slice(0, NAMED_CAP);
}

/**
 * Live lookup of one caller-named candidate. owner/repo and GitHub URLs go to GitHub; a bare name goes to the
 * registry of the stack (rust: crates, node: npm, python: PyPI). Other stacks take bare names only as "not applicable".
 */
export async function verifyNamed(name: string, stack: string, env: { gh?: GhRunner; registry: RegistryDeps }): Promise<Candidate> {
  if (name.includes("/") || /^https:\/\/github\.com\//i.test(name)) return verifyGithub(name, { gh: env.gh });
  if (stack === "rust") {
    return verifyRegistryCandidate({ source: "crates", name, url: `https://crates.io/crates/${name}`, verified: false }, env.registry);
  }
  if (stack === "node") {
    return verifyRegistryCandidate(
      { source: "npm", name, url: `https://www.npmjs.com/package/${name}`, verified: false },
      env.registry,
    );
  }
  if (stack === "python") return lookupPypi(name, env.registry);
  return { source: "github", name, url: name, verified: false, dropReason: "not applicable to this stack" };
}

function uniqueStrings(list: string[]): string[] {
  const seen = new Map<string, string>();
  for (const s of list) if (!seen.has(s.toLowerCase())) seen.set(s.toLowerCase(), s);
  return [...seen.values()];
}

/** Maps items with at most `limit` running at once. Results keep the input order. */
async function mapPool<T, R>(items: T[], limit: number, fn: (item: T) => Promise<R>): Promise<R[]> {
  const out: R[] = new Array(items.length);
  let next = 0;
  const worker = async (): Promise<void> => {
    while (next < items.length) {
      const i = next++;
      out[i] = await fn(items[i] as T);
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
}

interface Env {
  agentDir: string;
  now: Clock;
  registry: RegistryDeps;
  gh?: GhRunner;
  ask?: RepoHintDeps["ask"];
}

interface PartRun {
  result: PartResult;
  cached: boolean;
}

/** One part: cache hit, or a fresh search. The result is cached only when no source failed. */
async function runPart(part: PartSpec, stack: string, allow: readonly string[], env: Env, signal?: AbortSignal): Promise<PartRun> {
  // cacheKey hashes only name and role, so the caller's names go into the role text: a different list is a different key.
  const named = namedNamesOf(part);
  const keyPart: PartSpec = named.length > 0 ? { name: part.name, role: `${part.role} [named: ${named.join(", ")}]` } : part;
  const key = cacheKey({ stack, part: keyPart, allow });
  const cacheDeps = { agentDir: env.agentDir, now: env.now };
  const hit = await cacheGet<PartResult>(key, cacheDeps);
  if (hit) return { result: hit, cached: true };
  throwIfAborted(signal);

  const notes: string[] = [];
  const query = nameQuery(part, stack);
  const agentDir = env.agentDir;
  let geminiFailed = false;
  // Wraps the Gemini call so a failure is visible here (geminiRepoHints itself returns [] on failure).
  const ask: RepoHintDeps["ask"] = async (q, mode) => {
    try {
      if (env.ask) return await env.ask(q, mode);
      const timeout = AbortSignal.timeout(GEMINI_TIMEOUT_MS);
      const combined = signal ? AbortSignal.any([signal, timeout]) : timeout;
      return await geminiAnswer({ query: q, mode }, combined, { agentDir });
    } catch (err) {
      geminiFailed = true;
      throw err;
    }
  };

  const registryP: Promise<Candidate[]> =
    stack === "rust" || stack === "node"
      ? registryCandidates(stack, query, env.registry).catch(() => {
          notes.push("registry search failed");
          return [];
        })
      : Promise.resolve([]);
  const githubP = searchGithub(shortQuery(query), { gh: env.gh }).catch(() => {
    notes.push("GitHub search failed");
    return [] as Candidate[];
  });
  const hintsP = geminiRepoHints(part, stack, { ask, agentDir }).then((names) => {
    if (geminiFailed) notes.push("Gemini repo hints failed");
    return names;
  });
  const namedP: Promise<Candidate[]> = Promise.all(
    named.map((n) =>
      verifyNamed(n, stack, env).catch((): Candidate => ({ source: "github", name: n, url: n, verified: false, dropReason: "lookup failed" })),
    ),
  );
  const [registryFound, githubFound, hints, namedFound] = await Promise.all([registryP, githubP, hintsP, namedP]);
  throwIfAborted(signal);

  // Gemini hints first, then search results; capped so both sources get a share.
  const names = uniqueStrings([...hints, ...githubFound.map((c) => c.repo ?? c.name)]).slice(0, GITHUB_VERIFY_CAP);
  const githubVerified = await Promise.all(names.map((n) => verifyGithub(n, { gh: env.gh })));
  if (githubVerified.some(isLookupFailure)) notes.push("GitHub lookup failed");
  throwIfAborted(signal);

  let pypi: Candidate[] = [];
  if (stack === "python") {
    const repoNames = uniqueStrings(names.slice(0, PYPI_CAP).map((n) => n.split("/").pop() ?? n));
    pypi = await Promise.all(repoNames.map((n) => lookupPypi(n, env.registry)));
    if (pypi.some(isLookupFailure)) notes.push("PyPI lookup failed");
    throwIfAborted(signal);
  }
  if (registryFound.some(isLookupFailure)) notes.push("registry lookup failed");

  // Named candidates come first, so dedupe keeps the named one over a searched duplicate.
  if (namedFound.some(isLookupFailure)) notes.push("named lookup failed");
  const namedOk = namedFound.filter((c) => c.verified).map((c): Candidate => ({ ...c, named: true }));
  const namedDropped = namedFound.length - namedOk.length;

  const candidates = uniqueCandidates([...namedOk, ...registryFound, ...githubVerified, ...pypi]);
  const now = env.now();
  const scored = candidates.map((c) => scoreCandidate(c, part, { allow, now }));
  const decidedRaw = decide(part, scored);
  // A named name that does not exist is a normal result: a note, not a failure, so the result is still cached.
  const decided: PartResult =
    namedDropped > 0
      ? { ...decidedRaw, reasons: [...decidedRaw.reasons, `${namedDropped} named candidates do not exist or failed`] }
      : decidedRaw;
  const result: PartResult = { ...decided, reasons: [...decided.reasons, ...notes] };
  if (notes.length === 0) await cachePut(key, decided, cacheDeps);
  return { result, cached: false };
}

/** Markdown report for the request. Without parts: the instruction to split the goal first. Never throws. */
export async function runScout(req: ScoutRequest, deps: ReuseScoutDeps = {}, signal?: AbortSignal): Promise<string> {
  try {
    const { goal, stack } = req;
    if (!req.parts || req.parts.length === 0) return splitInstruction(goal, stack);
    if (req.parts.length > MAX_PARTS) {
      return `reuse_scout: at most ${MAX_PARTS} parts (got ${req.parts.length}). Merge parts and call again.`;
    }
    const allow = req.license_policy ?? DEFAULT_ALLOW;
    const agentDir = deps.agentDir ?? resolveAgentDir();
    const now = deps.now ?? Date.now;
    const env: Env = {
      agentDir,
      now,
      registry: { fetch: deps.fetch, sleep: deps.sleep, now },
      gh: deps.gh,
      ask: deps.ask,
    };
    const runs = await mapPool(req.parts, PART_CONCURRENCY, (part) => runPart(part, stack, allow, env, signal));
    throwIfAborted(signal);
    const results = enforceWrite(runs.map((r) => r.result));
    return renderReport(goal, stack, results, {
      cached: runs.every((r) => r.cached),
      generatedAt: new Date(now()).toISOString(),
    });
  } catch (err) {
    if (err instanceof ScoutAborted || signal?.aborted) return "reuse_scout cancelled.";
    return "reuse_scout failed: unexpected error. Try again, or split the goal differently.";
  }
}
