// Optional GitHub lookup for star count and archived flag. Results are cached in one JSON file in the caller's directory.
// Unauthenticated GitHub allows 60 requests per hour per IP, so callers budget the calls (see rank.ts).
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

export interface RepoStats {
  stars: number;
  archived: boolean;
  pushedAt?: string;
}

// `rateLimited` is true on 403 or 429. Callers should stop looking up more repositories.
export class StarsError extends Error {
  rateLimited: boolean;

  constructor(message: string, rateLimited: boolean) {
    super(message);
    this.name = "StarsError";
    this.rateLimited = rateLimited;
  }
}

export interface StarsOptions {
  cacheDir: string;
  ttlMs?: number;
  timeoutMs?: number;
  baseUrl?: string;
  fetchFn?: typeof fetch;
  now?: () => number;
}

interface CacheRow {
  fetchedAt: number;
  // null means GitHub answered 404 (missing or private repository).
  stats: RepoStats | null;
}

const SEGMENT = /^[A-Za-z0-9_.-]+$/;

// Reads owner and repo from a GitHub repository URL. Returns undefined for any other host or shape.
export function parseGithubRepo(url: string): { owner: string; repo: string } | undefined {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return undefined;
  }
  if (parsed.hostname !== "github.com") return undefined;
  const [owner, rawRepo] = parsed.pathname.split("/").filter((part) => part !== "");
  if (!owner || !rawRepo) return undefined;
  const repo = rawRepo.replace(/\.git$/, "");
  return SEGMENT.test(owner) && SEGMENT.test(repo) ? { owner, repo } : undefined;
}

// Our own cache file. A file that does not parse, or is not an object, counts as an empty cache.
function readRows(file: string): Record<string, CacheRow> {
  try {
    const rows: unknown = JSON.parse(readFileSync(file, "utf8"));
    return typeof rows === "object" && rows !== null ? (rows as Record<string, CacheRow>) : {};
  } catch {
    return {};
  }
}

// Reads the three fields used. A missing or wrongly typed star count counts as 0. The body must be an object.
function parseRepoStats(body: unknown): RepoStats | undefined {
  if (typeof body !== "object" || body === null) return undefined;
  const stars = "stargazers_count" in body && typeof body.stargazers_count === "number" ? body.stargazers_count : 0;
  const archived = "archived" in body && body.archived === true;
  const pushed = "pushed_at" in body && typeof body.pushed_at === "string" ? body.pushed_at : undefined;
  return { stars, archived, ...(pushed ? { pushedAt: pushed } : {}) };
}

// Fetches GET /repos/{owner}/{repo}. Cache hits make no request. Errors other than 404 are thrown.
export async function repoStats(owner: string, repo: string, opts: StarsOptions): Promise<RepoStats | null> {
  const file = join(opts.cacheDir, "github-stars.json");
  const key = `${owner}/${repo}`;
  const now = opts.now ?? Date.now;
  const ttlMs = opts.ttlMs ?? 24 * 3_600_000;
  const rows = readRows(file);
  const hit = rows[key];
  if (hit && now() - hit.fetchedAt < ttlMs) return hit.stats;

  const base = (opts.baseUrl ?? "https://api.github.com").replace(/\/+$/, "");
  const fetchFn = opts.fetchFn ?? fetch;
  let res: Response;
  try {
    res = await fetchFn(`${base}/repos/${owner}/${repo}`, {
      headers: { accept: "application/vnd.github+json", "user-agent": "spidair-discover" },
      signal: AbortSignal.timeout(opts.timeoutMs ?? 5_000),
    });
  } catch (err) {
    throw new StarsError(`github: network error: ${err instanceof Error ? err.message : String(err)}`, false);
  }
  if (res.status === 404) {
    persist(file, rows, key, null, now());
    return null;
  }
  if (!res.ok) {
    throw new StarsError(`github: HTTP ${res.status} for ${key}`, res.status === 403 || res.status === 429);
  }
  const body: unknown = await res.json();
  const stats = parseRepoStats(body);
  if (!stats) throw new StarsError(`github: unexpected body for ${key}`, false);
  persist(file, rows, key, stats, now());
  return stats;
}

function persist(file: string, rows: Record<string, CacheRow>, key: string, stats: RepoStats | null, fetchedAt: number): void {
  mkdirSync(dirname(file), { recursive: true });
  rows[key] = { fetchedAt, stats };
  writeFileSync(file, JSON.stringify(rows));
}
