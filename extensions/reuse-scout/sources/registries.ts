// crates.io, npm and PyPI lookups for reuse_scout. Search returns unverified candidates; verify confirms each one live.
// Every crates.io request carries the User-Agent crates.io requires and is throttled to one per second.
import type { Candidate, Clock, Fetch } from "../types.ts";

export interface RegistryDeps {
  fetch?: Fetch;
  sleep?: (ms: number) => Promise<void>;
  now?: Clock;
}

const CRATES_USER_AGENT = "reuse-scout/0.1 (+https://github.com/y0c0ms/spidair)";
const CRATES_INTERVAL_MS = 1000;

const defaultSleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

// Throttle state is keyed by the sleep function (the default one is shared), so every crates request in a process
// is spaced by at least CRATES_INTERVAL_MS, while tests that inject their own sleep get an independent timeline.
const cratesGates = new WeakMap<object, { last?: number }>();

async function cratesGet(url: string, deps: RegistryDeps): Promise<Response> {
  const sleep = deps.sleep ?? defaultSleep;
  const now = deps.now ?? Date.now;
  let gate = cratesGates.get(sleep);
  if (!gate) {
    gate = {};
    cratesGates.set(sleep, gate);
  }
  const t = now();
  let at = t;
  if (gate.last !== undefined) {
    const wait = gate.last + CRATES_INTERVAL_MS - t;
    if (wait > 0) {
      await sleep(wait);
      at = t + wait;
    }
  }
  gate.last = at;
  const fetchFn = deps.fetch ?? fetch;
  return fetchFn(url, { headers: { "User-Agent": CRATES_USER_AGENT, Accept: "application/json" } });
}

async function getJson(url: string, deps: RegistryDeps): Promise<Response> {
  const fetchFn = deps.fetch ?? fetch;
  return fetchFn(url, { headers: { Accept: "application/json" } });
}

// owner/repo for a GitHub URL (git+https, .git suffix, ssh forms accepted); undefined otherwise.
export function githubRepo(url: unknown): string | undefined {
  if (typeof url !== "string") return undefined;
  const m = /github\.com[/:]([^/\s]+)\/([^/\s#?]+?)(?:\.git)?\/?$/i.exec(url.trim());
  return m ? `${m[1]}/${m[2]}` : undefined;
}

function strOrUndef(v: unknown): string | undefined {
  return typeof v === "string" && v.length > 0 ? v : undefined;
}

function numOrUndef(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function failure(c: Candidate, res: Response): Candidate {
  if (res.status === 404) return { ...c, verified: false, dropReason: "does not exist" };
  return { ...c, verified: false, dropReason: `lookup failed (${res.status})` };
}

function errorName(e: unknown): string {
  return e instanceof Error ? e.name : "error";
}

export async function searchCrates(query: string, deps: RegistryDeps, limit = 5): Promise<Candidate[]> {
  const params = new URLSearchParams({ q: query, per_page: String(limit), sort: "relevance" });
  const res = await cratesGet(`https://crates.io/api/v1/crates?${params}`, deps);
  if (!res.ok) throw new Error(`crates search failed (${res.status})`);
  const body = (await res.json()) as { crates?: Array<Record<string, unknown>> };
  return (body.crates ?? []).map((k): Candidate => {
    const name = String(k.name);
    return {
      source: "crates",
      name,
      url: `https://crates.io/crates/${name}`,
      description: strOrUndef(k.description),
      downloads: numOrUndef(k.downloads),
      lastRelease: strOrUndef(k.updated_at),
      repo: githubRepo(k.repository),
      verified: false,
    };
  });
}

export async function searchNpm(query: string, deps: RegistryDeps, limit = 5): Promise<Candidate[]> {
  const params = new URLSearchParams({ text: query, size: String(limit) });
  const res = await getJson(`https://registry.npmjs.org/-/v1/search?${params}`, deps);
  if (!res.ok) throw new Error(`npm search failed (${res.status})`);
  const body = (await res.json()) as { objects?: Array<{ package: Record<string, unknown> }> };
  return (body.objects ?? []).map(({ package: p }): Candidate => {
    const name = String(p.name);
    const links = (p.links ?? {}) as Record<string, unknown>;
    return {
      source: "npm",
      name,
      url: `https://www.npmjs.com/package/${name}`,
      description: strOrUndef(p.description),
      lastRelease: strOrUndef(p.date),
      repo: githubRepo(links.repository),
      verified: false,
    };
  });
}

// Classifier names mapped to SPDX ids; only the common ones, anything else stays unknown.
const CLASSIFIER_SPDX: Record<string, string> = {
  "License :: OSI Approved :: MIT License": "MIT",
  "License :: OSI Approved :: Apache Software License": "Apache-2.0",
  "License :: OSI Approved :: Mozilla Public License 2.0 (MPL 2.0)": "MPL-2.0",
};

function pypiLicense(info: Record<string, unknown>): string | undefined {
  const field = strOrUndef(info.license);
  if (field && field.length <= 64 && !field.includes("\n")) return field;
  const classifiers = Array.isArray(info.classifiers) ? (info.classifiers as unknown[]) : [];
  for (const cl of classifiers) {
    if (typeof cl === "string" && CLASSIFIER_SPDX[cl]) return CLASSIFIER_SPDX[cl];
  }
  return undefined;
}

function pypiLatestUpload(releases: unknown): string | undefined {
  if (!releases || typeof releases !== "object") return undefined;
  let latest: string | undefined;
  for (const files of Object.values(releases as Record<string, unknown>)) {
    if (!Array.isArray(files)) continue;
    for (const f of files as Array<Record<string, unknown>>) {
      const t = strOrUndef(f.upload_time_iso_8601) ?? (strOrUndef(f.upload_time) ? `${f.upload_time}Z` : undefined);
      if (t && (latest === undefined || t > latest)) latest = t;
    }
  }
  return latest;
}

// Fills in what the live lookup returned; fields it did not return keep the search values.
function verified(c: Candidate, patch: Partial<Candidate>): Candidate {
  const defined = Object.fromEntries(Object.entries(patch).filter(([, v]) => v !== undefined));
  return { ...c, ...defined, verified: true };
}

async function verifyCrates(c: Candidate, deps: RegistryDeps): Promise<Candidate> {
  const res = await cratesGet(`https://crates.io/api/v1/crates/${encodeURIComponent(c.name)}`, deps);
  if (!res.ok) return failure(c, res);
  const body = (await res.json()) as { crate: Record<string, unknown>; versions?: Array<Record<string, unknown>> };
  const crate = body.crate;
  const versions = body.versions ?? [];
  const newest = versions.find((v) => v.num === crate.newest_version) ?? versions[0];
  return verified(c, {
    description: strOrUndef(crate.description),
    license: strOrUndef(newest?.license),
    lastRelease: strOrUndef(newest?.created_at),
    downloads: numOrUndef(crate.downloads),
    repo: githubRepo(crate.repository),
  });
}

async function verifyNpm(c: Candidate, deps: RegistryDeps): Promise<Candidate> {
  const res = await getJson(`https://registry.npmjs.org/${encodeURIComponent(c.name)}`, deps);
  if (!res.ok) return failure(c, res);
  const doc = (await res.json()) as Record<string, unknown>;
  const tags = (doc["dist-tags"] ?? {}) as Record<string, unknown>;
  const latest = strOrUndef(tags.latest);
  const versions = (doc.versions ?? {}) as Record<string, Record<string, unknown> | undefined>;
  const time = (doc.time ?? {}) as Record<string, unknown>;
  const latestLicense = latest ? versions[latest]?.license : undefined;
  return verified(c, {
    description: strOrUndef(doc.description),
    license: strOrUndef(latestLicense) ?? strOrUndef(doc.license),
    lastRelease: latest ? strOrUndef(time[latest]) : undefined,
    repo: githubRepo((doc.repository as { url?: unknown } | undefined)?.url),
  });
}

async function verifyPypi(c: Candidate, deps: RegistryDeps): Promise<Candidate> {
  const res = await getJson(`https://pypi.org/pypi/${encodeURIComponent(c.name)}/json`, deps);
  if (!res.ok) return failure(c, res);
  const body = (await res.json()) as { info?: Record<string, unknown>; releases?: unknown };
  const info = body.info ?? {};
  const urls = (info.project_urls ?? {}) as Record<string, unknown>;
  const linkUrl = strOrUndef(urls.Homepage) ?? strOrUndef(urls.Source);
  const repo =
    githubRepo(urls.Source) ?? githubRepo(urls.Homepage) ?? githubRepo(info.home_page);
  return verified(c, {
    description: strOrUndef(info.summary),
    license: pypiLicense(info),
    lastRelease: pypiLatestUpload(body.releases),
    url: linkUrl ?? c.url,
    repo,
  });
}

// Live lookup of one candidate by its source. Never throws: a 404 is "does not exist", any other failure is "lookup failed".
export async function verifyRegistryCandidate(c: Candidate, deps: RegistryDeps): Promise<Candidate> {
  try {
    if (c.source === "crates") return await verifyCrates(c, deps);
    if (c.source === "npm") return await verifyNpm(c, deps);
    if (c.source === "pypi") return await verifyPypi(c, deps);
    return { ...c, verified: false, dropReason: `lookup failed (unsupported source ${c.source})` };
  } catch (e) {
    return { ...c, verified: false, dropReason: `lookup failed (${errorName(e)})` };
  }
}

export async function lookupPypi(name: string, deps: RegistryDeps): Promise<Candidate> {
  const c: Candidate = {
    source: "pypi",
    name,
    url: `https://pypi.org/project/${name}/`,
    verified: false,
  };
  return verifyRegistryCandidate(c, deps);
}

function dedupeByName(list: Candidate[]): Candidate[] {
  const seen = new Set<string>();
  return list.filter((c) => {
    const key = c.name.toLowerCase();
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

// Search and verify for a stack: rust -> crates.io, node -> npm, anything else -> []. Verification runs sequentially.
export async function registryCandidates(
  stack: string,
  query: string,
  deps: RegistryDeps,
  limit = 5,
): Promise<Candidate[]> {
  let found: Candidate[];
  if (stack === "rust") found = await searchCrates(query, deps, limit);
  else if (stack === "node") found = await searchNpm(query, deps, limit);
  else return [];
  const out: Candidate[] = [];
  for (const c of dedupeByName(found)) out.push(await verifyRegistryCandidate(c, deps));
  return dedupeByName(out);
}
