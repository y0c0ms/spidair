// Local skills index with a refresh policy. The file is JSON lines: "skill", "repo" and "search" records.
// Nothing is installed here. The catalog only stores entries that sources.ts parsed.
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { loadConfig } from "../../_shared/config.ts";
import { DEFAULT_IGNORE_DIRS, HttpError, skillEntry, StopRun } from "./sources.ts";
import type { Frontmatter, SkillsMpOptions, Sources } from "./sources.ts";
import type { CachedSkill, Origin, RepoInfo, RepoRecord, SkillEntry } from "./types.ts";

const DAY_MS = 86_400_000;
const FILE_NAME = "skills-index.jsonl";

export interface SkillsConfig {
  // Expanded first and ranked first in search.
  preferredSources: string[];
  // Expanded after the preferred sources, in this order.
  curatedRepos: string[];
  topics: string[];
  minStars: number;
  pushedWithinMonths: number;
  topicLimit: number;
  ignoreDirs: string[];
  // Requests (GitHub, raw and SkillsMP) per refresh run.
  requestBudget: number;
  // Stop before a GitHub window drops to this many requests.
  apiReserve: number;
}

export const SKILLS_DEFAULTS: SkillsConfig = {
  preferredSources: ["addyosmani/agent-skills", "anthropics/skills"],
  curatedRepos: [
    "openai/skills",
    "microsoft/skills",
    "vercel-labs/skills",
    "ComposioHQ/awesome-claude-skills",
    "VoltAgent/awesome-agent-skills",
    "obsidianmd/obsidian-skills",
  ],
  topics: ["agent-skills", "claude-skills", "agent-skill"],
  minStars: 50,
  pushedWithinMonths: 6,
  topicLimit: 30,
  ignoreDirs: DEFAULT_IGNORE_DIRS,
  requestBudget: 150,
  apiReserve: 5,
};

// Reads the "discover" namespace of the shared config, under the "skills" key.
export function loadSkillsConfig(): SkillsConfig {
  const ns = loadConfig<{ skills?: Partial<SkillsConfig> }>("discover", {});
  return { ...SKILLS_DEFAULTS, ...ns.skills };
}

// $SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent.
export function defaultAgentDir(env: Record<string, string | undefined> = process.env): string {
  return env.SPIDAIR_AGENT_DIR || join(homedir(), ".config", "spidair", "agent");
}

// The key that makes an entry unique. Repo names compare without case.
export function skillKey(sourceRepo: string, path: string): string {
  return `${sourceRepo.toLowerCase()}\n${path}`;
}

export interface CatalogOptions {
  // Directory for skills-index.jsonl. Default: <agent dir>/discover.
  dir?: string;
  ttlDays?: number;
  now?: () => number;
}

export interface RefreshReport {
  stopped: "done" | "budget" | "rate-limit" | "error";
  retryAt?: string;
  requests: number;
  reposExpanded: string[];
  reposFresh: string[];
  skillsFetched: number;
  skillsFresh: number;
  skillsInvalid: number;
  topicSearches: number;
  errors: { target: string; message: string }[];
}

export class SkillCatalog {
  readonly file: string;
  private readonly now: () => number;
  private readonly ttlMs: number;
  private readonly skills = new Map<string, CachedSkill>();
  private readonly repos = new Map<string, RepoRecord>();
  private readonly searches = new Map<string, string>();

  constructor(opts: CatalogOptions = {}) {
    this.file = join(opts.dir ?? join(defaultAgentDir(), "discover"), FILE_NAME);
    this.now = opts.now ?? Date.now;
    this.ttlMs = (opts.ttlDays ?? 7) * DAY_MS;
  }

  entries(): SkillEntry[] {
    return [...this.skills.values()];
  }

  repoRecords(): RepoRecord[] {
    return [...this.repos.values()];
  }

  // Reads the file. Bad lines are counted and skipped.
  async load(): Promise<{ records: number; skipped: number }> {
    let text: string;
    try {
      text = await readFile(this.file, "utf8");
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code === "ENOENT") return { records: 0, skipped: 0 };
      throw err;
    }
    let records = 0;
    let skipped = 0;
    for (const line of text.split("\n")) {
      if (!line.trim()) continue;
      let rec: unknown;
      try {
        rec = JSON.parse(line);
      } catch {
        skipped++;
        continue;
      }
      if (this.absorb(rec)) records++;
      else skipped++;
    }
    return { records, skipped };
  }

  // Writes the whole index to a temp file, then renames it over the old one.
  async save(): Promise<void> {
    const lines: string[] = [];
    for (const s of this.skills.values()) lines.push(JSON.stringify({ ...s, kind: "skill" }));
    for (const r of this.repos.values()) lines.push(JSON.stringify({ ...r, kind: "repo" }));
    for (const [topic, fetchedAt] of this.searches) lines.push(JSON.stringify({ kind: "search", topic, fetchedAt }));
    await mkdir(dirname(this.file), { recursive: true });
    const tmp = `${this.file}.${process.pid}.tmp`;
    await writeFile(tmp, `${lines.join("\n")}\n`);
    await rename(tmp, this.file);
  }

  // Adds or replaces one skill. A later entry with the same repo and path replaces the earlier one.
  upsertSkill(entry: SkillEntry): void {
    this.skills.set(skillKey(entry.sourceRepo, entry.path), { ...entry, fetchedAt: this.iso() });
  }

  // True when a timestamp is missing, unreadable or older than the TTL.
  isStale(iso: string | undefined): boolean {
    if (!iso) return true;
    const t = Date.parse(iso);
    return Number.isNaN(t) || this.now() - t >= this.ttlMs;
  }

  // Refreshes only what is stale. Curated repos come first, then topic search, then topic repos by stars.
  // A run stops at the request budget or at a rate limit, and reports where it stopped.
  async refresh(sources: Sources, cfg: SkillsConfig): Promise<RefreshReport> {
    const report: RefreshReport = {
      stopped: "done",
      requests: 0,
      reposExpanded: [],
      reposFresh: [],
      skillsFetched: 0,
      skillsFresh: 0,
      skillsInvalid: 0,
      topicSearches: 0,
      errors: [],
    };
    try {
      const order = unique([...cfg.preferredSources, ...cfg.curatedRepos]);
      for (const full of order) await this.expandRepo(sources, cfg, full, "curated", report);
      await this.discoverTopics(sources, cfg, report);
      const topicRepos = this.repoRecords()
        .filter((r) => r.origin === "topic" && this.isStale(r.expandedAt))
        .sort((a, b) => b.stars - a.stars);
      for (const r of topicRepos) await this.expandRepo(sources, cfg, r.fullName, "topic", report);
    } catch (err) {
      if (err instanceof StopRun) {
        report.stopped = err.reason;
        report.retryAt = err.retryAt;
      } else {
        report.stopped = "error";
        report.errors.push({ target: "run", message: err instanceof Error ? err.message : String(err) });
      }
    } finally {
      report.requests = sources.requests;
      await this.save();
    }
    return report;
  }

  // Keyword search on SkillsMP. Results are stored like the others, so they are searchable later.
  async searchSkillsMp(sources: Sources, query: string, opts: SkillsMpOptions = {}): Promise<SkillEntry[]> {
    const found = await sources.skillsMp(query, opts);
    for (const e of found) this.upsertSkill(e);
    await this.save();
    return found;
  }

  private iso(): string {
    return new Date(this.now()).toISOString();
  }

  private absorb(rec: unknown): boolean {
    if (typeof rec !== "object" || rec === null) return false;
    const r = rec as Record<string, unknown>;
    if (r.kind === "skill" && typeof r.sourceRepo === "string" && typeof r.path === "string" && typeof r.description === "string") {
      this.skills.set(skillKey(r.sourceRepo, r.path), r as unknown as CachedSkill);
      return true;
    }
    if (r.kind === "repo" && typeof r.fullName === "string") {
      this.repos.set(r.fullName.toLowerCase(), r as unknown as RepoRecord);
      return true;
    }
    if (r.kind === "search" && typeof r.topic === "string" && typeof r.fetchedAt === "string") {
      this.searches.set(r.topic, r.fetchedAt);
      return true;
    }
    return false;
  }

  // Expands one repo. Curated repos always get a fresh repo call. Topic repos keep the metadata from search.
  // The tree is read when the repo is stale. Each SKILL.md is read when its own entry is stale.
  private async expandRepo(
    sources: Sources,
    cfg: SkillsConfig,
    full: string,
    origin: Origin,
    report: RefreshReport,
  ): Promise<void> {
    const key = full.toLowerCase();
    let rec = this.repos.get(key);
    if (rec && !this.isStale(rec.expandedAt)) {
      report.reposFresh.push(full);
      return;
    }
    try {
      if (!rec || origin === "curated") {
        const info: RepoInfo = await sources.repo(full);
        rec = { ...info, origin, fetchedAt: this.iso(), expandedAt: rec?.expandedAt };
        this.repos.set(key, rec);
      }
      const listing = await sources.tree(rec);
      let complete = !listing.truncated;
      if (listing.truncated) report.errors.push({ target: full, message: "tree truncated by GitHub, listing is partial" });
      if (complete) this.dropMissingSkills(full, new Set(listing.skillPaths));
      for (const path of listing.skillPaths) {
        const cached = this.skills.get(skillKey(full, path));
        if (cached && !this.isStale(cached.fetchedAt)) {
          report.skillsFresh++;
          continue;
        }
        let fm: Frontmatter;
        try {
          fm = await sources.frontmatter(rec, path);
        } catch (err) {
          if (!(err instanceof HttpError)) throw err;
          report.errors.push({ target: `${full}:${path}`, message: err.message });
          complete = false;
          continue;
        }
        const entry = skillEntry({ repo: rec, path, fm, rootFiles: listing.rootFiles, origin });
        if (!entry) {
          report.skillsInvalid++;
          continue;
        }
        this.upsertSkill(entry);
        report.skillsFetched++;
      }
      if (complete) rec.expandedAt = this.iso();
      this.repos.set(key, rec);
      report.reposExpanded.push(full);
    } catch (err) {
      if (!(err instanceof HttpError)) throw err;
      report.errors.push({ target: full, message: err.message });
    }
  }

  // Reads the topic searches that are stale, and adds the repos they find. Forks and archived repos are skipped.
  private async discoverTopics(sources: Sources, cfg: SkillsConfig, report: RefreshReport): Promise<void> {
    const since = new Date(this.now() - cfg.pushedWithinMonths * 30 * DAY_MS).toISOString().slice(0, 10);
    for (const topic of cfg.topics) {
      if (!this.isStale(this.searches.get(topic))) continue;
      let found: RepoInfo[];
      try {
        found = await sources.searchRepos(topic, { minStars: cfg.minStars, pushedSince: since, perPage: cfg.topicLimit });
      } catch (err) {
        if (!(err instanceof HttpError)) throw err;
        report.errors.push({ target: `topic:${topic}`, message: err.message });
        continue;
      }
      report.topicSearches++;
      for (const r of found) {
        if (r.fork || r.archived) continue;
        const key = r.fullName.toLowerCase();
        const prev = this.repos.get(key);
        this.repos.set(key, { ...r, origin: prev?.origin ?? "topic", fetchedAt: this.iso(), expandedAt: prev?.expandedAt });
      }
      this.searches.set(topic, this.iso());
    }
  }

  // Removes curated and topic skills of a repo whose SKILL.md is gone from the tree.
  private dropMissingSkills(full: string, keep: Set<string>): void {
    const repo = full.toLowerCase();
    for (const [k, s] of this.skills) {
      if (s.origin !== "skillsmp" && s.sourceRepo.toLowerCase() === repo && !keep.has(s.path)) this.skills.delete(k);
    }
  }
}

function unique(items: string[]): string[] {
  return [...new Set(items)];
}
