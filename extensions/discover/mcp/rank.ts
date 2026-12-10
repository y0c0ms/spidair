// Quality filter and ranking for registry entries. The registry holds many low-quality entries, so this hides the
// unusable ones and orders the rest by signals a reader can check: source link, install route, recency, namespace,
// keywords and optionally GitHub stars.
import { convertEntry } from "./convert.ts";
import { parseGithubRepo, StarsError, type RepoStats } from "./stars.ts";
import type { InstallKind, RankedServer, RankResult, RegistryServerEntry, RejectedServer } from "./types.ts";

export type StarLookup = (owner: string, repo: string) => Promise<RepoStats | null>;

export interface RankOptions {
  query?: string;
  topN?: number;
  // Epoch milliseconds, used for recency. Default: now.
  now?: number;
  // Hide entries without a repository link. Default: true.
  requireRepository?: boolean;
  // Maximum GitHub lookups for this call. Cached and uncached lookups both count. Default: 0.
  starLookups?: number;
  stars?: StarLookup;
}

interface Scored {
  entry: RegistryServerEntry;
  kind: InstallKind;
  score: number;
  reasons: string[];
  risks: string[];
  repo?: { owner: string; repo: string };
}

export type Assessment = { ok: true; scored: Scored } | { ok: false; reason: string };

const OFFICIAL = "io.modelcontextprotocol.registry/official";
const PUBLISHER = "io.modelcontextprotocol.registry/publisher-provided";

// Scores one entry without network access. Hidden entries carry a reason. Visible entries carry score, reasons and risks.
export function assessEntry(entry: RegistryServerEntry, opts: { query?: string; now: number; requireRepository: boolean }): Assessment {
  const s = entry.server;
  const meta = entry._meta?.[OFFICIAL];
  if (meta?.status && meta.status !== "active") return { ok: false, reason: `status ${meta.status}` };
  const description = s.description.trim();
  if (description === "") return { ok: false, reason: "empty description" };
  const repoUrl = s.repository?.url;
  if (!repoUrl && opts.requireRepository) return { ok: false, reason: "no repository link" };
  const conv = convertEntry(entry);
  if (!conv.ok) return { ok: false, reason: conv.reason };

  const reasons: string[] = [];
  const risks = [...conv.value.risks];
  let score = 0;

  const repo = repoUrl ? parseGithubRepo(repoUrl) : undefined;
  if (repoUrl) {
    score += 20;
    reasons.push("repository link");
  } else {
    score -= 25;
    reasons.push("no repository link");
  }
  if (repo) {
    score += 10;
    reasons.push("GitHub repository");
  } else if (repoUrl) {
    score -= 5;
    reasons.push("repository is not on GitHub");
  }

  if (conv.value.kind === "remote") {
    score += 10;
    reasons.push("remote streamable-http server");
  } else {
    score += 15;
    reasons.push(`installable ${conv.value.kind} package`);
  }

  if (s.name.includes("/")) {
    score += 5;
    reasons.push("namespaced name");
  }
  if (entry._meta?.[PUBLISHER]) {
    score += 5;
    reasons.push("publisher metadata");
  }

  const dated = meta?.updatedAt ?? meta?.publishedAt;
  const days = dated ? (opts.now - Date.parse(dated)) / 86_400_000 : Number.NaN;
  if (Number.isFinite(days)) {
    reasons.push(`updated ${Math.round(days)} days ago`);
    if (days <= 30) score += 20;
    else if (days <= 180) score += 12;
    else if (days <= 365) score += 5;
    else if (days > 730) score -= 10;
  }

  if (description.length < 30) {
    score -= 5;
    reasons.push("very short description");
  }

  const terms = (opts.query ?? "").toLowerCase().split(/\s+/).filter((t) => t.length >= 2);
  const haystack = `${s.name} ${s.title ?? ""} ${description}`.toLowerCase();
  const matched = terms.filter((t) => haystack.includes(t));
  if (matched.length > 0) {
    score += Math.min(3, matched.length) * 4;
    reasons.push(`matches: ${matched.join(", ")}`);
  }

  return { ok: true, scored: { entry, kind: conv.value.kind, score, reasons, risks, repo } };
}

// One entry per server name. The registry marks the latest version with `isLatest`. Otherwise the newest date wins.
function latestPerName(entries: RegistryServerEntry[]): RegistryServerEntry[] {
  const byName = new Map<string, RegistryServerEntry>();
  const key = (e: RegistryServerEntry) => {
    const meta = e._meta?.[OFFICIAL];
    return `${meta?.isLatest ? 1 : 0} ${meta?.updatedAt ?? meta?.publishedAt ?? ""}`;
  };
  for (const e of entries) {
    const prev = byName.get(e.server.name);
    if (!prev || key(e) > key(prev)) byName.set(e.server.name, e);
  }
  return [...byName.values()];
}

function byScore(a: Scored, b: Scored): number {
  return b.score - a.score || a.entry.server.name.localeCompare(b.entry.server.name);
}

// Filters, scores and sorts. Star lookups go to the best-scored GitHub candidates, within the budget.
// A GitHub error is recorded and ranking goes on. A rate limit stops further lookups.
export async function rankServers(entries: RegistryServerEntry[], opts: RankOptions = {}): Promise<RankResult> {
  const now = opts.now ?? Date.now();
  const requireRepository = opts.requireRepository ?? true;
  const rejected: RejectedServer[] = [];
  const scored: Scored[] = [];
  for (const entry of latestPerName(entries)) {
    const r = assessEntry(entry, { query: opts.query, now, requireRepository });
    if (r.ok) scored.push(r.scored);
    else rejected.push({ name: entry.server.name, reason: r.reason });
  }
  scored.sort(byScore);

  let starLookups = 0;
  const starErrors: string[] = [];
  const budget = opts.starLookups ?? 0;
  if (opts.stars && budget > 0) {
    for (const candidate of scored) {
      if (starLookups >= budget) break;
      if (!candidate.repo) continue;
      starLookups++;
      try {
        const stats = await opts.stars(candidate.repo.owner, candidate.repo.repo);
        if (stats === null) {
          candidate.score -= 15;
          candidate.reasons.push("GitHub repository not found");
          candidate.risks.push("GitHub repository not found: it may be private or removed");
        } else {
          candidate.score += Math.min(20, Math.round(6 * Math.log10(stats.stars + 1)));
          candidate.reasons.push(`${stats.stars} GitHub stars`);
          if (stats.archived) {
            candidate.score -= 30;
            candidate.risks.push("repository is archived");
          }
        }
      } catch (err) {
        starErrors.push(err instanceof Error ? err.message : String(err));
        if (err instanceof StarsError && err.rateLimited) break;
      }
    }
    scored.sort(byScore);
  }

  const topN = opts.topN ?? 10;
  const ranked: RankedServer[] = scored.slice(0, topN).map((c) => ({
    name: c.entry.server.name,
    title: c.entry.server.title,
    description: c.entry.server.description,
    version: c.entry.server.version,
    repository: c.entry.server.repository?.url,
    kind: c.kind,
    score: c.score,
    reasons: c.reasons,
    risks: c.risks,
    entry: c.entry,
  }));
  return { ranked, rejected, starLookups, starErrors };
}
