// Network sources for the skills catalog, and the pure parsers they use.
// Every request spends one unit of the run budget. A rate limit or an empty budget throws StopRun,
// which the catalog turns into a report. Parsers take JSON or text, so tests run on fixtures.
import type { HarnessHint, Origin, RepoInfo, SkillEntry } from "./types.ts";

export const GITHUB_API = "https://api.github.com";
export const GITHUB_RAW = "https://raw.githubusercontent.com";
export const SKILLSMP_BASE = "https://skillsmp.com";
export const DEFAULT_IGNORE_DIRS = ["node_modules", "template", "templates"];

const USER_AGENT = "spidair-discover/0.1";
const REPO_NAME = /^[\w.-]+\/[\w.-]+$/;
const MAX_FRONTMATTER_LINES = 40;
const MAX_FRONTMATTER_BYTES = 32 * 1024;
const DEFAULT_WAIT_MS = 60_000;

// Stops the run. `reason` says which limit was hit. `retryAt` is an ISO time when a rate limit resets.
export class StopRun extends Error {
  reason: "budget" | "rate-limit";
  retryAt?: string;

  constructor(reason: "budget" | "rate-limit", retryAt?: string) {
    super(reason === "budget" ? "request budget used up" : `rate limit reached${retryAt ? `, retry at ${retryAt}` : ""}`);
    this.name = "StopRun";
    this.reason = reason;
    this.retryAt = retryAt;
  }
}

// A non-limit HTTP failure for one request. The catalog records it and moves on.
export class HttpError extends Error {
  status: number;

  constructor(status: number, url: string) {
    super(`HTTP ${status} for ${url}`);
    this.name = "HttpError";
    this.status = status;
  }
}

// Counts requests for one run. Once the max is reached, take() throws StopRun.
export class RequestBudget {
  private used = 0;
  readonly max: number;

  constructor(max: number) {
    this.max = max;
  }

  take(): void {
    if (this.used >= this.max) throw new StopRun("budget");
    this.used++;
  }

  get count(): number {
    return this.used;
  }
}

export interface Frontmatter {
  name?: string;
  description?: string;
}

export interface TreeListing {
  skillPaths: string[];
  rootFiles: string[];
  truncated: boolean;
}

export interface SearchRepoOptions {
  minStars: number;
  pushedSince: string;
  perPage: number;
}

export interface SkillsMpOptions {
  limit?: number;
  sortBy?: "stars" | "recent";
  creator?: string;
  category?: string;
}

// ---------- pure parsers ----------

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function asRecord(v: unknown, what: string): Record<string, unknown> {
  if (!isRecord(v)) throw new Error(`bad ${what} response`);
  return v;
}

function str(v: unknown, what: string): string {
  if (typeof v !== "string" || v === "") throw new Error(`missing ${what}`);
  return v;
}

function num(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) ? v : 0;
}

function nonEmpty(v: string | undefined): string | undefined {
  const t = v?.trim();
  return t ? t : undefined;
}

// The last folder of a path. "skills/pdf/SKILL.md" gives "pdf". A root SKILL.md gives "".
export function folderName(path: string): string {
  const segs = path.split("/");
  return segs.length >= 2 ? segs[segs.length - 2] : "";
}

// Reads one git tree response. Keeps SKILL.md blobs outside the ignored folders, and the files at the repo root.
export function parseTree(json: unknown, ignoreDirs: readonly string[]): TreeListing {
  const root = asRecord(json, "tree");
  const tree = Array.isArray(root.tree) ? root.tree : [];
  const skillPaths: string[] = [];
  const rootFiles: string[] = [];
  for (const item of tree) {
    if (!isRecord(item) || item.type !== "blob" || typeof item.path !== "string") continue;
    const path = item.path;
    const segs = path.split("/");
    if (segs.length === 1) rootFiles.push(path);
    if (segs[segs.length - 1] !== "SKILL.md") continue;
    if (segs.slice(0, -1).some((s) => ignoreDirs.includes(s))) continue;
    skillPaths.push(path);
  }
  return { skillPaths, rootFiles, truncated: root.truncated === true };
}

// Reads a repository object from GET /repos/{owner}/{repo} or from a search item.
export function parseRepo(json: unknown): RepoInfo {
  const o = asRecord(json, "repo");
  const lic = isRecord(o.license) ? o.license.spdx_id : undefined;
  return {
    fullName: str(o.full_name, "full_name"),
    stars: num(o.stargazers_count),
    pushedAt: typeof o.pushed_at === "string" ? o.pushed_at : "",
    defaultBranch: typeof o.default_branch === "string" && o.default_branch ? o.default_branch : "main",
    license: typeof lic === "string" && lic !== "NOASSERTION" ? lic : undefined,
    topics: Array.isArray(o.topics) ? o.topics.filter((t): t is string => typeof t === "string") : [],
    archived: o.archived === true,
    fork: o.fork === true,
  };
}

// Reads GET /search/repositories. A bad item is skipped, not fatal.
export function parseSearch(json: unknown): RepoInfo[] {
  const o = asRecord(json, "search");
  const items = Array.isArray(o.items) ? o.items : [];
  const out: RepoInfo[] = [];
  for (const item of items) {
    try {
      out.push(parseRepo(item));
    } catch {
      // Skip the item.
    }
  }
  return out;
}

// Turns a github.com tree or blob URL into repo, ref and SKILL.md path. Other URLs give undefined.
export function githubLocation(url: unknown): { sourceRepo: string; ref: string; path: string } | undefined {
  if (typeof url !== "string") return undefined;
  const m = /^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/(tree|blob)\/([^/]+)\/?(.*)$/.exec(url.trim());
  if (!m) return undefined;
  const sourceRepo = m[1];
  const ref = m[3];
  const rest = m[4].replace(/\/+$/, "");
  if (rest === "") return { sourceRepo, ref, path: "SKILL.md" };
  if (rest === "SKILL.md" || rest.endsWith("/SKILL.md")) return { sourceRepo, ref, path: rest };
  if (m[2] === "blob") return undefined;
  return { sourceRepo, ref, path: `${rest}/SKILL.md` };
}

// Reads the SkillsMP search response. Entries without a github.com location or a description are dropped,
// because the owner needs a source to check.
export function parseSkillsMp(json: unknown): SkillEntry[] {
  const root = asRecord(json, "skillsmp");
  if (root.success === false) throw new Error("skillsmp reported an error");
  const data = asRecord(root.data, "skillsmp data");
  const list = Array.isArray(data.skills) ? data.skills : [];
  const out: SkillEntry[] = [];
  for (const item of list) {
    if (!isRecord(item)) continue;
    const loc = githubLocation(item.githubUrl);
    const description = typeof item.description === "string" ? item.description.trim() : "";
    if (!loc || !description) continue;
    const name = typeof item.name === "string" && item.name.trim() ? item.name.trim() : folderName(loc.path);
    out.push({
      id: `${loc.sourceRepo}#${loc.path}`,
      name,
      description,
      sourceRepo: loc.sourceRepo,
      path: loc.path,
      ref: loc.ref,
      stars: num(item.stars),
      updatedAt: typeof item.updatedAt === "number" ? new Date(item.updatedAt * 1000).toISOString() : "",
      harnessHints: harnessHints(loc.path, [], []),
      origin: "skillsmp",
    });
  }
  return out;
}

// Which harness a skill was written for. Path segments, root files and repo topics all count.
const HINT_ORDER: HarnessHint[] = ["claude", "codex", "pi", "agents-md"];

export function harnessHints(path: string, topics: readonly string[], rootFiles: readonly string[]): HarnessHint[] {
  const found = new Set<HarnessHint>();
  for (const seg of path.split("/")) {
    if (seg === ".claude") found.add("claude");
    if (seg === ".codex") found.add("codex");
    if (seg === ".pi") found.add("pi");
  }
  for (const f of rootFiles) {
    if (f === "CLAUDE.md") found.add("claude");
    if (f === "AGENTS.md") found.add("agents-md");
  }
  for (const t of topics) {
    const topic = t.toLowerCase();
    if (topic === "claude" || topic.startsWith("claude-")) found.add("claude");
    if (topic === "codex" || topic.startsWith("codex-")) found.add("codex");
    if (topic === "pi" || topic.startsWith("pi-")) found.add("pi");
    if (topic === "agents-md" || topic === "agentsmd") found.add("agents-md");
  }
  return HINT_ORDER.filter((h) => found.has(h));
}

// Builds an entry from a repo, a SKILL.md path and its frontmatter. No description means no entry.
export function skillEntry(input: {
  repo: RepoInfo;
  path: string;
  fm: Frontmatter;
  rootFiles: readonly string[];
  origin: Origin;
}): SkillEntry | undefined {
  const { repo, path, fm, rootFiles, origin } = input;
  if (!fm.description) return undefined;
  return {
    id: `${repo.fullName}#${path}`,
    name: fm.name ?? (folderName(path) || repo.fullName.split("/")[1]),
    description: fm.description,
    sourceRepo: repo.fullName,
    path,
    ref: repo.defaultBranch,
    stars: repo.stars,
    updatedAt: repo.pushedAt,
    license: repo.license,
    harnessHints: harnessHints(path, repo.topics, rootFiles),
    origin,
  };
}

// Reads the first lines of a SKILL.md. Lenient on purpose: an unquoted value may contain ": ".
// Handles plain, quoted (double and single), block (| and >) and indented continuation values.
export function parseFrontmatter(text: string): Frontmatter {
  const lines = text.replace(/^\uFEFF/, "").split(/\r?\n/).slice(0, MAX_FRONTMATTER_LINES);
  if (lines[0]?.trim() !== "---") return {};
  const fields: Record<string, string> = {};
  let i = 1;
  while (i < lines.length && lines[i].trim() !== "---") {
    const m = /^([A-Za-z_][\w-]*):(.*)$/.exec(lines[i]);
    i++;
    if (!m) continue;
    const rest = m[2].trim();
    let value: string;
    if (rest.startsWith('"') || rest.startsWith("'")) {
      const q = readQuoted(rest, lines, i);
      value = q.value;
      i = q.next;
    } else if (/^[|>][+-]?\d*$/.test(rest)) {
      const b = readBlock(rest.startsWith("|"), lines, i);
      value = b.value;
      i = b.next;
    } else {
      const parts = [rest];
      while (i < lines.length && /^\s+\S/.test(lines[i])) {
        parts.push(lines[i].trim());
        i++;
      }
      value = parts.filter(Boolean).join(" ");
    }
    fields[m[1]] = value;
  }
  return { name: nonEmpty(fields.name), description: nonEmpty(fields.description) };
}

function findClose(s: string, q: string): number {
  for (let k = 0; k < s.length; k++) {
    if (q === '"' && s[k] === "\\") {
      k++;
      continue;
    }
    if (s[k] === q) {
      if (q === "'" && s[k + 1] === "'") {
        k++;
        continue;
      }
      return k;
    }
  }
  return -1;
}

function unescapeQuoted(s: string, q: string): string {
  if (q === "'") return s.replace(/''/g, "'");
  return s.replace(/\\(["\\/nt])/g, (_, c: string) => (c === "n" ? "\n" : c === "t" ? "\t" : c));
}

// A quoted value may run over several lines. The lines are joined with a space.
function readQuoted(first: string, lines: string[], next: number): { value: string; next: number } {
  const q = first[0];
  let text = first.slice(1);
  let i = next;
  for (;;) {
    const end = findClose(text, q);
    if (end >= 0) return { value: unescapeQuoted(text.slice(0, end), q), next: i };
    if (i >= lines.length || lines[i].trim() === "---") return { value: unescapeQuoted(text, q), next: i };
    text += ` ${lines[i].trim()}`;
    i++;
  }
}

// A block value is every following line that is indented, or blank. Literal (|) keeps newlines, folded (>) joins them.
function readBlock(literal: boolean, lines: string[], next: number): { value: string; next: number } {
  const block: string[] = [];
  let indent: number | undefined;
  let i = next;
  while (i < lines.length) {
    const line = lines[i];
    if (line.trim() === "") {
      block.push("");
      i++;
      continue;
    }
    const ind = /^ */.exec(line)?.[0].length ?? 0;
    if (ind === 0) break;
    indent ??= ind;
    if (ind < indent) break;
    block.push(line.slice(indent));
    i++;
  }
  while (block.length && block[block.length - 1] === "") block.pop();
  if (literal) return { value: block.join("\n"), next: i };
  let out = "";
  for (const l of block) {
    if (l === "") out += "\n";
    else out += out && !out.endsWith("\n") ? ` ${l}` : l;
  }
  return { value: out, next: i };
}

// ---------- HTTP helpers ----------

function iso(ms: number): string {
  return new Date(ms).toISOString();
}

function intHeader(headers: Headers, name: string): number | undefined {
  const v = headers.get(name);
  return v !== null && /^\d+$/.test(v) ? Number(v) : undefined;
}

function epochIso(value: string | null): string | undefined {
  return value && /^\d+$/.test(value) ? iso(Number(value) * 1000) : undefined;
}

async function discard(res: Response): Promise<void> {
  await res.body?.cancel().catch(() => undefined);
}

// Reads only the first lines of a raw file. Stops at 40 lines or 32 KB, whichever comes first.
async function readHead(res: Response): Promise<string> {
  if (!res.body) return "";
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let text = "";
  let bytes = 0;
  try {
    while (bytes < MAX_FRONTMATTER_BYTES) {
      const { value, done } = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      text += decoder.decode(value, { stream: true });
      if (text.split("\n").length > MAX_FRONTMATTER_LINES) break;
    }
  } finally {
    await reader.cancel().catch(() => undefined);
  }
  return text;
}

function repoPath(fullName: string): string {
  if (!REPO_NAME.test(fullName)) throw new Error(`bad repo name: ${fullName}`);
  return fullName;
}

export interface SourcesOptions {
  budget: RequestBudget;
  ignoreDirs?: readonly string[];
  // Stop before the next GitHub call once this many requests remain in the current window.
  apiReserve?: number;
  now?: () => number;
  fetch?: typeof fetch;
  apiBase?: string;
  rawBase?: string;
  skillsMpBase?: string;
  githubToken?: string;
  skillsMpKey?: string;
}

interface Limit {
  remaining?: number;
  resetAt?: string;
}

// Fetches repos, trees, frontmatter and search results. Keeps the last rate-limit headers seen.
export class Sources {
  private readonly budget: RequestBudget;
  private readonly ignoreDirs: readonly string[];
  private readonly apiReserve: number;
  private readonly now: () => number;
  private readonly fetcher: typeof fetch;
  private readonly apiBase: string;
  private readonly rawBase: string;
  private readonly skillsMpBase: string;
  private readonly githubToken?: string;
  private readonly skillsMpKey?: string;
  private readonly limits = new Map<"core" | "search", Limit>();
  private skillsMpMinute?: number;
  private skillsMpDaily?: number;
  private skillsMpDailyReset?: string;

  constructor(opts: SourcesOptions) {
    this.budget = opts.budget;
    this.ignoreDirs = opts.ignoreDirs ?? DEFAULT_IGNORE_DIRS;
    this.apiReserve = opts.apiReserve ?? 5;
    this.now = opts.now ?? Date.now;
    this.fetcher = opts.fetch ?? ((input, init) => fetch(input, init));
    this.apiBase = opts.apiBase ?? GITHUB_API;
    this.rawBase = opts.rawBase ?? GITHUB_RAW;
    this.skillsMpBase = opts.skillsMpBase ?? SKILLSMP_BASE;
    this.githubToken = opts.githubToken;
    this.skillsMpKey = opts.skillsMpKey;
  }

  get requests(): number {
    return this.budget.count;
  }

  // GET /repos/{owner}/{repo}
  async repo(fullName: string): Promise<RepoInfo> {
    return parseRepo(await this.api("core", `${this.apiBase}/repos/${repoPath(fullName)}`));
  }

  // GET /repos/{owner}/{repo}/git/trees/{ref}?recursive=1
  async tree(repo: RepoInfo): Promise<TreeListing> {
    const url = `${this.apiBase}/repos/${repoPath(repo.fullName)}/git/trees/${encodeURIComponent(repo.defaultBranch)}?recursive=1`;
    return parseTree(await this.api("core", url), this.ignoreDirs);
  }

  // GET /search/repositories for one topic. Results are sorted by stars.
  async searchRepos(topic: string, opts: SearchRepoOptions): Promise<RepoInfo[]> {
    const q = `topic:${topic} stars:>=${opts.minStars} pushed:>=${opts.pushedSince}`;
    const url = `${this.apiBase}/search/repositories?q=${encodeURIComponent(q)}&sort=stars&order=desc&per_page=${opts.perPage}`;
    return parseSearch(await this.api("search", url));
  }

  // Raw SKILL.md text, read as far as the frontmatter goes. Raw files have no rate-limit headers.
  async frontmatter(repo: RepoInfo, path: string): Promise<Frontmatter> {
    this.budget.take();
    const file = path.split("/").map((s) => encodeURIComponent(s)).join("/");
    const url = `${this.rawBase}/${repoPath(repo.fullName)}/${encodeURIComponent(repo.defaultBranch)}/${file}`;
    const res = await this.fetcher(url, { headers: { "User-Agent": USER_AGENT } });
    if (res.status === 429) {
      await discard(res);
      throw new StopRun("rate-limit", this.retryAt(res.headers));
    }
    if (!res.ok) {
      await discard(res);
      throw new HttpError(res.status, url);
    }
    return parseFrontmatter(await readHead(res));
  }

  // GET /api/v1/skills/search on SkillsMP. Honours the minute and daily counters from earlier responses.
  async skillsMp(query: string, opts: SkillsMpOptions = {}): Promise<SkillEntry[]> {
    if (this.skillsMpMinute === 0) throw new StopRun("rate-limit", iso(this.now() + DEFAULT_WAIT_MS));
    if (this.skillsMpDaily === 0) throw new StopRun("rate-limit", this.skillsMpDailyReset);
    this.budget.take();
    const params = new URLSearchParams({ q: query });
    if (opts.limit) params.set("limit", String(Math.min(opts.limit, 50)));
    if (opts.sortBy) params.set("sortBy", opts.sortBy);
    if (opts.creator) params.set("creator", opts.creator);
    if (opts.category) params.set("category", opts.category);
    const url = `${this.skillsMpBase}/api/v1/skills/search?${params.toString()}`;
    const headers: Record<string, string> = { "User-Agent": USER_AGENT, Accept: "application/json" };
    if (this.skillsMpKey) headers.Authorization = `Bearer ${this.skillsMpKey}`;
    const res = await this.fetcher(url, { headers });
    this.skillsMpMinute = intHeader(res.headers, "x-ratelimit-minute-remaining") ?? this.skillsMpMinute;
    this.skillsMpDaily = intHeader(res.headers, "x-ratelimit-daily-remaining") ?? this.skillsMpDaily;
    this.skillsMpDailyReset = epochIso(res.headers.get("x-ratelimit-daily-reset")) ?? this.skillsMpDailyReset;
    if (res.status === 429) {
      await discard(res);
      throw new StopRun("rate-limit", this.retryAt(res.headers));
    }
    if (!res.ok) {
      await discard(res);
      throw new HttpError(res.status, url);
    }
    return parseSkillsMp(await res.json());
  }

  // One GitHub API call. Stops first when the window is nearly used up, so the owner keeps some quota.
  private async api(kind: "core" | "search", url: string): Promise<unknown> {
    const limit = this.limits.get(kind);
    if (limit?.remaining !== undefined && limit.remaining <= this.apiReserve) {
      throw new StopRun("rate-limit", limit.resetAt);
    }
    this.budget.take();
    const res = await this.fetcher(url, { headers: this.githubHeaders() });
    const remaining = intHeader(res.headers, "x-ratelimit-remaining");
    if (remaining !== undefined) {
      this.limits.set(kind, { remaining, resetAt: epochIso(res.headers.get("x-ratelimit-reset")) });
    }
    const limited =
      res.status === 429 || (res.status === 403 && (remaining === 0 || res.headers.has("retry-after")));
    if (limited) {
      await discard(res);
      throw new StopRun("rate-limit", this.retryAt(res.headers));
    }
    if (!res.ok) {
      await discard(res);
      throw new HttpError(res.status, url);
    }
    return res.json();
  }

  private githubHeaders(): Record<string, string> {
    const headers: Record<string, string> = {
      Accept: "application/vnd.github+json",
      "User-Agent": USER_AGENT,
      "X-GitHub-Api-Version": "2022-11-28",
    };
    if (this.githubToken) headers.Authorization = `Bearer ${this.githubToken}`;
    return headers;
  }

  // When a limited request may run again. Retry-After first, then the reset epoch, then one minute.
  private retryAt(headers: Headers): string {
    const after = headers.get("retry-after");
    if (after) {
      const secs = Number(after);
      if (Number.isFinite(secs)) return iso(this.now() + secs * 1000);
      const t = Date.parse(after);
      if (!Number.isNaN(t)) return iso(t);
    }
    return epochIso(headers.get("x-ratelimit-reset")) ?? iso(this.now() + DEFAULT_WAIT_MS);
  }
}

// Builds Sources with tokens from the environment. Tokens are only sent as headers and never printed.
export function sourcesFromEnv(
  opts: Omit<SourcesOptions, "githubToken" | "skillsMpKey">,
  env: Record<string, string | undefined> = process.env,
): Sources {
  return new Sources({
    ...opts,
    githubToken: env.GITHUB_TOKEN || undefined,
    skillsMpKey: env.SKILLSMP_API_KEY || undefined,
  });
}
