// Test fixtures: watcher-shaped runs (RunInfo) and their rail rows. Not loaded by the app.
import { buildForest, type Env, type RunInfo } from "../swarm-watch/model.ts";
import { railNodes, type SwarmNode } from "./model.ts";

export const NOW = 1_700_000_000_000;
export const MIN = 60_000;

export function watchEnv(over: Partial<Env> = {}): Env {
  return {
    now: NOW,
    pidAlive: () => true,
    streamStallMs: 2 * MIN,
    toolStallMs: 45 * MIN,
    childQuietMs: 20 * MIN,
    ...over,
  };
}

/** A running worker that streamed a moment ago, unless overridden. */
export function run(over: Partial<RunInfo> & { runId: string }): RunInfo {
  return {
    mode: "single",
    state: "running",
    kind: "worker",
    lastChangeMs: NOW - 5_000,
    streamMs: NOW - 5_000,
    streamType: "message_update",
    childIds: [],
    resumeRefused: false,
    ...over,
  };
}

/** Fills childIds from parentId, in list order. */
export function linked(runs: RunInfo[]): RunInfo[] {
  for (const r of runs) {
    if (!r.parentId) continue;
    const parent = runs.find((p) => p.runId === r.parentId);
    if (parent && !parent.childIds.includes(r.runId)) parent.childIds.push(r.runId);
  }
  return runs;
}

export function rowsFor(runs: RunInfo[], opts: { leadsMode?: boolean; env?: Env } = {}): SwarmNode[] {
  return railNodes(buildForest(linked(runs), opts.env ?? watchEnv()), { leadsMode: opts.leadsMode ?? true, managerModel: "gemini-4-neon" });
}

/** Lead with two live workers and one finished worker, plus an idle sibling lead. */
export function sampleRuns(): RunInfo[] {
  return [
    run({ runId: "lead-tui", agent: "TUI Lead", kind: "lead", tokens: 4000 }),
    run({ runId: "dev-mermaid", agent: "dev-mermaid", parentId: "lead-tui", tokens: 3000, task: "Fix mermaid colors" }),
    run({ runId: "dev-diff", agent: "dev-diff", parentId: "lead-tui", tokens: 2000, lastChangeMs: NOW - 90_000 }),
    run({ runId: "dev-keys", agent: "dev-keys", parentId: "lead-tui", tokens: 3000, state: "complete" }),
    run({ runId: "lead-idle", agent: "Docs Lead", kind: "lead", state: "complete", tokens: 500 }),
  ];
}
