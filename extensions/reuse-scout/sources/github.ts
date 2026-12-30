// GitHub source of reuse_scout: repository search and single-repo verification through the gh CLI.
// gh stderr is never echoed (it may hold tokens); only a fixed "Not Found" marker is kept for 404s.
import { execFile } from "node:child_process";
import type { Candidate, GhRunner } from "../types.ts";

const SEARCH_FIELDS = "fullName,description,stargazersCount,pushedAt,isArchived,isFork,license,url";
const SEARCH_TIMEOUT_MS = 20000;
const MAX_BUFFER = 8 * 1024 * 1024;
const GITHUB_PREFIX = /^(?:https?:\/\/)?(?:www\.)?github\.com\//i;
const OWNER_RE = /^[A-Za-z0-9](?:[A-Za-z0-9-]*)$/;
const REPO_RE = /^[A-Za-z0-9._-]+$/;

// gh search reports only a lowercase key; map the common keys to SPDX ids. Unknown keys stay unset.
const LICENSE_KEYS: Record<string, string> = {
  mit: "MIT",
  "apache-2.0": "Apache-2.0",
  "gpl-2.0": "GPL-2.0-only",
  "gpl-3.0": "GPL-3.0-only",
  "lgpl-2.1": "LGPL-2.1-only",
  "lgpl-3.0": "LGPL-3.0-only",
  "agpl-3.0": "AGPL-3.0-only",
  "bsd-2-clause": "BSD-2-Clause",
  "bsd-3-clause": "BSD-3-Clause",
  "mpl-2.0": "MPL-2.0",
  isc: "ISC",
  unlicense: "Unlicense",
  "cc0-1.0": "CC0-1.0",
};

interface LicenseLike {
  spdx_id?: string | null;
  spdxId?: string | null;
  key?: string | null;
}

interface SearchRepo {
  fullName: string;
  description?: string | null;
  stargazersCount?: number;
  pushedAt?: string;
  isArchived?: boolean;
  isFork?: boolean;
  license?: LicenseLike | null;
  url: string;
}

interface ApiRepo {
  full_name: string;
  html_url: string;
  description?: string | null;
  stargazers_count?: number;
  pushed_at?: string;
  archived?: boolean;
  fork?: boolean;
  license?: LicenseLike | null;
}

// The default runner: `gh` from PATH, stdout only. Rejects without stderr text.
export function ghRunner(): GhRunner {
  return (args) =>
    new Promise<string>((resolve, reject) => {
      execFile("gh", args, { timeout: SEARCH_TIMEOUT_MS, maxBuffer: MAX_BUFFER }, (err, stdout, stderr) => {
        if (!err) return resolve(String(stdout));
        const e = err as NodeJS.ErrnoException & { signal?: string | null };
        if (e.code === "ENOENT") return reject(new Error("gh not installed"));
        if (/HTTP 404|Not Found/.test(String(stderr ?? ""))) return reject(new Error("gh failed: Not Found"));
        reject(new Error(`gh failed: ${typeof e.code === "number" ? e.code : (e.signal ?? "error")}`));
      });
    });
}

function spdxOf(license: LicenseLike | null | undefined): string | undefined {
  if (!license) return undefined;
  const id = license.spdx_id ?? license.spdxId;
  if (id && id !== "NOASSERTION") return id;
  return license.key ? LICENSE_KEYS[license.key.toLowerCase()] : undefined;
}

export async function searchGithub(query: string, deps: { gh?: GhRunner } = {}, limit = 8): Promise<Candidate[]> {
  const gh = deps.gh ?? ghRunner();
  const out = await gh(["search", "repos", query, "--limit", String(limit), "--json", SEARCH_FIELDS]);
  const repos = JSON.parse(out) as SearchRepo[];
  return repos.map((r) => ({
    source: "github",
    name: r.fullName,
    url: r.url,
    repo: r.fullName,
    description: r.description || undefined,
    stars: r.stargazersCount,
    lastRelease: r.pushedAt,
    archived: r.isArchived,
    fork: r.isFork,
    license: spdxOf(r.license),
    verified: false,
  }));
}

// Returns "owner/repo" for an owner/repo or github.com URL, otherwise null.
export function parseRepoRef(ref: string): string | null {
  const trimmed = ref.trim();
  const isUrl = GITHUB_PREFIX.test(trimmed);
  const path = trimmed.replace(GITHUB_PREFIX, "").split(/[?#]/)[0] ?? "";
  const parts = path.split("/").filter(Boolean);
  if (isUrl ? parts.length < 2 : parts.length !== 2) return null;
  const owner = parts[0] ?? "";
  const repo = (parts[1] ?? "").replace(/\.git$/, "");
  if (!OWNER_RE.test(owner) || !REPO_RE.test(repo) || repo === "." || repo === "..") return null;
  return `${owner}/${repo}`;
}

export async function verifyGithub(ref: string, deps: { gh?: GhRunner } = {}): Promise<Candidate> {
  const slug = parseRepoRef(ref);
  if (!slug) return { source: "github", name: ref, url: ref, verified: false, dropReason: "not a repository" };
  const repoUrl = `https://github.com/${slug}`;
  try {
    const gh = deps.gh ?? ghRunner();
    const r = JSON.parse(await gh(["api", `repos/${slug}`])) as ApiRepo;
    return {
      source: "github",
      name: r.full_name,
      url: r.html_url,
      repo: r.full_name,
      description: r.description || undefined,
      stars: r.stargazers_count,
      lastRelease: r.pushed_at,
      archived: r.archived,
      fork: r.fork,
      license: spdxOf(r.license),
      verified: true,
    };
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    const missing = /Not Found|404/.test(msg);
    return {
      source: "github",
      name: slug,
      url: repoUrl,
      verified: false,
      dropReason: missing ? "does not exist" : "lookup failed",
    };
  }
}

export function dedupeKey(c: Candidate): string {
  return c.repo ? c.repo.toLowerCase() : `${c.source}:${c.name.toLowerCase()}`;
}
