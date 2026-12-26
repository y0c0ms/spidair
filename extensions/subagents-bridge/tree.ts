// Per-level counts of the sub agent tree, read from pi-subagents' status snapshot (data.asyncSnapshot.runs).
// The snapshot nests child runs under `children` and a run's steps under `steps`. Nesting is the parent link:
// a node's direct children are its `steps` and its `children`. Level 0 is the top-level runs (the manager in a
// lead tree), level 1 their direct children (leads), level 2 theirs (workers), and so on. Pure, so tests load it directly.
// The snapshot is bounded by the package (maxDepth 3 by default), so a deeper level is not shown.
export interface LevelCount {
  level: number;
  total: number;
  active: number;
}

export interface TreeCounts {
  levels: LevelCount[];
  total: number;
  active: number;
}

const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);
const ACTIVE_STATES: Record<string, true> = { queued: true, running: true, pending: true, starting: true };
const MAX_LEVELS = 16;

function isActive(node: Record<string, unknown>): boolean {
  const state = typeof node.state === "string" ? node.state : typeof node.status === "string" ? node.status : undefined;
  return state !== undefined && ACTIVE_STATES[state] === true;
}

function childrenOf(node: Record<string, unknown>): Record<string, unknown>[] {
  const out: Record<string, unknown>[] = [];
  for (const key of ["steps", "children"]) {
    const list = node[key];
    if (Array.isArray(list)) for (const item of list) if (isObject(item)) out.push(item);
  }
  return out;
}

/** Counts every node of the snapshot per level. A reply without a snapshot counts nothing. */
export function treeCounts(snapshot: unknown): TreeCounts {
  const levels: LevelCount[] = [];
  const visit = (node: Record<string, unknown>, level: number): void => {
    if (level >= MAX_LEVELS) return;
    const entry = levels[level] ?? { level, total: 0, active: 0 };
    entry.total += 1;
    if (isActive(node)) entry.active += 1;
    levels[level] = entry;
    for (const child of childrenOf(node)) visit(child, level + 1);
  };
  const runs = isObject(snapshot) && Array.isArray(snapshot.runs) ? snapshot.runs : [];
  for (const run of runs) if (isObject(run)) visit(run, 0);
  const filled = levels.filter((l): l is LevelCount => l !== undefined);
  return {
    levels: filled,
    total: filled.reduce((sum, l) => sum + l.total, 0),
    active: filled.reduce((sum, l) => sum + l.active, 0),
  };
}

/** One line for the command: `level 0: 1  level 1: 3  level 2: 8   total 12 (active 2)`. An empty tree says so. */
export function formatTreeCounts(counts: TreeCounts): string {
  if (counts.levels.length === 0) return "no sub agents in this session";
  const parts = counts.levels.map((l) => `level ${l.level}: ${l.total}`);
  return `${parts.join("  ")}   total ${counts.total} (active ${counts.active})`;
}
