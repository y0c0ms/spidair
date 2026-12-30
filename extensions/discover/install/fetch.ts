// Fetches one skill folder from GitHub at a pinned commit. Nothing fetched is executed here.
import { checkRelativePath, decodeText, isLicenseFile, LIMITS, parseFrontmatter } from "./files.ts";
import type { Limits, SkillFile } from "./files.ts";

export interface SkillRef {
  repo: string; // "owner/name"
  path: string; // folder inside the repo that holds SKILL.md, for example "skills/pdf"
  ref: string; // branch, tag or commit; resolved to a full SHA before any file is read
}

export interface FetchOptions {
  apiBase?: string; // default https://api.github.com (tests point this at loopback)
  rawBase?: string; // default https://raw.githubusercontent.com
  fetch?: typeof fetch;
  limits?: Limits;
  now?: () => Date;
}

export interface Skipped {
  path: string;
  reason: string;
}

export interface FetchedSkill {
  repo: string;
  path: string;
  ref: string;
  sha: string; // full commit SHA; every file was read at this SHA
  committedAt: string;
  fetchedAt: string;
  files: SkillFile[];
  skipped: Skipped[];
  license: { frontmatter?: string; files: string[] };
}

export type FetchErrorCode = "invalid" | "not-found" | "rate-limit" | "limit" | "tree" | "network";

export class FetchError extends Error {
  code: FetchErrorCode;

  constructor(code: FetchErrorCode, message: string) {
    super(message);
    this.name = "FetchError";
    this.code = code;
  }
}

const GITHUB_API = "https://api.github.com";
const GITHUB_RAW = "https://raw.githubusercontent.com";
const USER_AGENT = "spidair-discover";
const TIMEOUT_MS = 20_000;

// Extensions skipped before any download. Fetching them would add bytes and never yield text.
const BINARY_EXT =
  /\.(png|jpe?g|gif|webp|bmp|ico|tiff?|pdf|zip|gz|tgz|tar|7z|rar|xz|bz2|woff2?|ttf|otf|eot|mp3|mp4|mov|wav|ogg|webm|avi|exe|dll|so|dylib|bin|pyc|class|jar|docx|xlsx|pptx|odt|ods|sqlite)$/i;

const REPO = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;
const REF = /^[A-Za-z0-9._/-]{1,200}$/;

export function checkSkillRef(ref: SkillRef): void {
  if (!REPO.test(ref.repo) || ref.repo.split("/").some((s) => s === "." || s === "..")) {
    throw new FetchError("invalid", `repo must look like owner/name: ${ref.repo}`);
  }
  if (!REF.test(ref.ref) || ref.ref.startsWith("-")) throw new FetchError("invalid", `bad ref: ${ref.ref}`);
  const bad = checkRelativePath(ref.path);
  if (bad) throw new FetchError("invalid", `bad skill path ${ref.path}: ${bad}`);
}

async function request(doFetch: typeof fetch, url: string, accept: string): Promise<Response> {
  let res: Response;
  try {
    res = await doFetch(url, {
      headers: { "User-Agent": USER_AGENT, Accept: accept },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
  } catch (e) {
    throw new FetchError("network", `request failed: ${url}: ${(e as Error).message}`);
  }
  if (res.status === 404) throw new FetchError("not-found", `not found: ${url}`);
  if ((res.status === 403 || res.status === 429) && res.headers.get("x-ratelimit-remaining") === "0") {
    const reset = Number(res.headers.get("x-ratelimit-reset"));
    const when = Number.isFinite(reset) && reset > 0 ? new Date(reset * 1000).toISOString() : "unknown time";
    throw new FetchError("rate-limit", `GitHub API rate limit reached; it resets at ${when}`);
  }
  if (!res.ok) throw new FetchError("network", `HTTP ${res.status} from ${url}`);
  return res;
}

async function getJson(doFetch: typeof fetch, url: string): Promise<any> {
  const res = await request(doFetch, url, "application/vnd.github+json");
  try {
    return await res.json();
  } catch {
    throw new FetchError("network", `invalid JSON from ${url}`);
  }
}

async function getBytes(doFetch: typeof fetch, url: string): Promise<Uint8Array> {
  const res = await request(doFetch, url, "*/*");
  return new Uint8Array(await res.arrayBuffer());
}

// Resolves a branch, tag or SHA to the full commit SHA, and returns the commit date too.
async function resolveRef(doFetch: typeof fetch, api: string, ref: SkillRef): Promise<{ sha: string; committedAt: string }> {
  const commit = await getJson(doFetch, `${api}/repos/${ref.repo}/commits/${encodeURIComponent(ref.ref)}`);
  const sha = typeof commit?.sha === "string" ? commit.sha : "";
  if (!/^[0-9a-f]{40}$/.test(sha)) throw new FetchError("invalid", `could not resolve ${ref.repo}@${ref.ref} to a commit`);
  const committedAt = typeof commit?.commit?.committer?.date === "string" ? commit.commit.committer.date : "";
  return { sha, committedAt };
}

interface Candidate {
  rel: string; // path inside the skill folder
  full: string; // path inside the repo
  size: number; // declared by the tree; checked again after download
}

// Fetches the skill folder. Refuses (never truncates) when the folder is over the limits, because a
// partial skill would be broken in a way the owner could not see.
export async function fetchSkill(ref: SkillRef, opts: FetchOptions = {}): Promise<FetchedSkill> {
  checkSkillRef(ref);
  const doFetch = opts.fetch ?? fetch;
  const api = (opts.apiBase ?? GITHUB_API).replace(/\/+$/, "");
  const raw = (opts.rawBase ?? GITHUB_RAW).replace(/\/+$/, "");
  const limits = opts.limits ?? LIMITS;

  const { sha, committedAt } = await resolveRef(doFetch, api, ref);
  const tree = await getJson(doFetch, `${api}/repos/${ref.repo}/git/trees/${sha}?recursive=1`);
  if (tree?.truncated === true) {
    throw new FetchError("tree", `repository tree is truncated at ${sha.slice(0, 12)}; the skill folder cannot be listed safely`);
  }

  const prefix = `${ref.path}/`;
  const candidates: Candidate[] = [];
  const skipped: Skipped[] = [];
  for (const entry of Array.isArray(tree?.tree) ? tree.tree : []) {
    if (entry?.type !== "blob" || typeof entry.path !== "string" || !entry.path.startsWith(prefix)) continue;
    const rel = entry.path.slice(prefix.length);
    const bad = checkRelativePath(rel);
    if (bad) throw new FetchError("invalid", `unsafe file name in skill folder: ${rel}: ${bad}`);
    if (entry.mode === "120000") {
      skipped.push({ path: rel, reason: "symlink" });
      continue;
    }
    if (BINARY_EXT.test(rel)) {
      skipped.push({ path: rel, reason: "binary extension" });
      continue;
    }
    candidates.push({ rel, full: entry.path, size: typeof entry.size === "number" ? entry.size : 0 });
  }

  if (!candidates.some((c) => c.rel === "SKILL.md")) {
    throw new FetchError("not-found", `${ref.path}/SKILL.md not found at ${sha.slice(0, 12)}`);
  }
  if (candidates.length > limits.maxFiles) {
    throw new FetchError("limit", `skill folder has ${candidates.length} files; the limit is ${limits.maxFiles}`);
  }
  const declared = candidates.reduce((sum, c) => sum + c.size, 0);
  if (declared > limits.maxTotalBytes) {
    throw new FetchError("limit", `skill folder is ${declared} bytes; the limit is ${limits.maxTotalBytes}`);
  }

  candidates.sort((a, b) => (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0));
  const files: SkillFile[] = [];
  let total = 0;
  for (const c of candidates) {
    const bytes = await getBytes(doFetch, `${raw}/${ref.repo}/${sha}/${c.full.split("/").map(encodeURIComponent).join("/")}`);
    total += bytes.byteLength;
    if (total > limits.maxTotalBytes) {
      throw new FetchError("limit", `skill folder grew past ${limits.maxTotalBytes} bytes while fetching`);
    }
    const text = decodeText(bytes);
    if (text === undefined) {
      skipped.push({ path: c.rel, reason: "binary content" });
      continue;
    }
    files.push({ path: c.rel, text });
  }

  const skillMd = files.find((f) => f.path === "SKILL.md");
  if (!skillMd) throw new FetchError("invalid", `SKILL.md is not text at ${sha.slice(0, 12)}`);
  const fm = parseFrontmatter(skillMd.text);
  const frontmatter = fm.ok ? fm.fields.license?.value : undefined;
  const now = opts.now ?? (() => new Date());

  return {
    repo: ref.repo,
    path: ref.path,
    ref: ref.ref,
    sha,
    committedAt,
    fetchedAt: now().toISOString(),
    files,
    skipped: skipped.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0)),
    license: { frontmatter, files: files.filter((f) => isLicenseFile(f.path)).map((f) => f.path) },
  };
}
