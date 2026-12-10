// Shared shapes for the skills catalog. Plain data only, no I/O.

export type HarnessHint = "claude" | "codex" | "pi" | "agents-md";

// Where an entry came from. Curated repos are listed in config, topic repos come from GitHub search,
// skillsmp entries come from a SkillsMP keyword search.
export type Origin = "curated" | "topic" | "skillsmp";

// One skill. `path` is the SKILL.md file inside `sourceRepo` at `ref`.
export interface SkillEntry {
  id: string;
  name: string;
  description: string;
  sourceRepo: string;
  path: string;
  ref: string;
  stars: number;
  updatedAt: string;
  license?: string;
  harnessHints: HarnessHint[];
  origin: Origin;
}

// A GitHub repository as the API reports it.
export interface RepoInfo {
  fullName: string;
  stars: number;
  pushedAt: string;
  defaultBranch: string;
  license?: string;
  topics: string[];
  archived: boolean;
  fork: boolean;
}

// A repository in the cache. `expandedAt` is set when its whole tree was read and every skill was fetched.
export interface RepoRecord extends RepoInfo {
  origin: Origin;
  fetchedAt: string;
  expandedAt?: string;
}

// A cached skill. `fetchedAt` drives the stale check.
export interface CachedSkill extends SkillEntry {
  fetchedAt: string;
}
