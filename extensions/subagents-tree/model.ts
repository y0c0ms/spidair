// Pure data model for the Swarm Side Rail (Hybrid Rail layout).
// The rail reads the same run dirs as the swarm watcher (extensions/swarm-watch/model.ts): one tree, one
// state per node. Mapped here into a 3-layer (Simple: Me -> Manager -> Devs) or 4-layer (Leads:
// Me -> Manager -> Leads -> Devs) list, with the live transcript read from each run's sessionFile (JSONL).
import { existsSync, readFileSync, statSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join, resolve } from "node:path";
import { buildForest, liveEnv, scanRuns, type Node as WatchNode, type ScanCache } from "../swarm-watch/model.ts";

export type AgentRole = "ME" | "MGR" | "LEAD" | "DEV";
/** The watcher's per-node state, plus the synthetic Manager row at the top of the rail. */
export type RailState = WatchNode["state"] | "manager";

export interface SwarmNode {
  id: string;
  parentId?: string;
  name: string;
  role: AgentRole;
  depth: number;
  state: RailState;
  stallKind?: WatchNode["stallKind"];
  /** Own age in ms since the last change of this run (the row timer). Undefined for the Manager row. */
  ownAgeMs?: number;
  /** Tokens of this run alone, when the watcher knows them. */
  tokens?: number;
  /** Tokens of this run plus all its descendants (shown on a collapsed row). */
  subtreeTokens: number;
  /** Number of descendant workers under this row (shown on a collapsed row). */
  workers: number;
  /** Model name, when the watcher knows it (empty otherwise). */
  model: string;
  task: string;
  /** Manager row only: the one-line note the transcript pane shows. */
  note?: string;
  sessionFile?: string;
  runDir?: string;
}

export interface RailLayoutConfig {
  railWidthPct: number; // 20..65 (% of terminal width)
  treeSplitPct: number; // 15..75 (% of rail height allocated to top tree)
}

export const DEFAULT_LAYOUT: RailLayoutConfig = {
  railWidthPct: 28,
  treeSplitPct: 45,
};

export function clampRailWidthPct(v: number): number {
  if (!Number.isFinite(v)) return DEFAULT_LAYOUT.railWidthPct;
  return Math.max(20, Math.min(65, Math.round(v)));
}

export function clampTreeSplitPct(v: number): number {
  if (!Number.isFinite(v)) return DEFAULT_LAYOUT.treeSplitPct;
  return Math.max(15, Math.min(75, Math.round(v)));
}

const isObj = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);

/** Strips internal pi-subagents acceptance-report JSON blocks from assistant replies. */
function stripAcceptanceReport(text: string): string {
  return text.replace(/```acceptance-report[\s\S]*?(?:```|$)/g, "").trim();
}

/** Reads the last messages & tool calls from a subagent's live Pi JSONL session file. */
export function readSessionTranscript(sessionFile: string, maxEntries = 60): string[] {
  if (!sessionFile || !existsSync(sessionFile)) return [];
  try {
    const raw = readFileSync(sessionFile, "utf8");
    const rawLines = raw.trim().split("\n").slice(-100);
    const out: string[] = [];
    for (const line of rawLines) {
      let entry: Record<string, unknown>;
      try {
        entry = JSON.parse(line) as Record<string, unknown>;
      } catch {
        continue;
      }
      if (entry.type !== "message" || !isObj(entry.message)) continue;
      const msg = entry.message;
      const role = typeof msg.role === "string" ? msg.role : "";
      const content = msg.content;
      if (role === "user") {
        const text =
          typeof content === "string"
            ? content
            : Array.isArray(content)
              ? content
                  .filter((b): b is Record<string, unknown> => isObj(b) && b.type === "text" && typeof b.text === "string")
                  .map((b) => String(b.text))
                  .join(" ")
              : "";
        if (text.trim()) out.push(`› ${text.trim().replace(/\s+/g, " ").slice(0, 220)}`);
      } else if (role === "assistant" && Array.isArray(content)) {
        for (const block of content) {
          if (!isObj(block)) continue;
          if (block.type === "toolCall" && typeof block.name === "string") {
            const args = isObj(block.arguments) ? block.arguments : {};
            const preview =
              typeof args.command === "string"
                ? args.command
                : typeof args.path === "string"
                  ? args.path
                  : "";
            out.push(`● ${block.name}${preview ? ` ${preview.replace(/\s+/g, " ").slice(0, 140)}` : ""}`);
          } else if (block.type === "text" && typeof block.text === "string") {
            const cleaned = stripAcceptanceReport(block.text);
            if (cleaned) {
              for (const tLine of cleaned.split("\n")) {
                out.push(tLine);
              }
            }
          }
        }
      } else if (role === "toolResult") {
        const toolName = typeof msg.toolName === "string" ? msg.toolName : "tool";
        const isErr = msg.isError === true;
        const text = Array.isArray(content)
          ? content
              .filter((b): b is Record<string, unknown> => isObj(b) && b.type === "text" && typeof b.text === "string")
              .map((b) => String(b.text))
              .join(" ")
          : "";
        if (text.trim()) {
          out.push(`${isErr ? "✕" : "  └"} [${toolName}] ${text.trim().replace(/\s+/g, " ").slice(0, 160)}`);
        }
      }
    }
    return out.slice(-maxEntries);
  } catch {
    return [];
  }
}

/** Root of pi-subagents' async run dirs (<root>/<runId>/status.json, events.jsonl); the rail and away read them. */
// Mirrors pi-subagents' resolveTempScopeId (src/shared/types.js): uid-<n> wherever process.getuid exists
// (Linux, macOS), user-<name> only where it does not (Windows). Guessing user-<name> everywhere left the
// rail with no sessionFile on Linux, so the transcript pane stayed empty.
export function asyncRunsRoot(
  opts: { env?: NodeJS.ProcessEnv; getuid?: (() => number) | undefined; base?: string } = {},
): string {
  const env = opts.env ?? process.env;
  const getuid = Object.hasOwn(opts, "getuid") ? opts.getuid : process.getuid?.bind(process);
  const base = opts.base ?? tmpdir();
  const configured = env.PI_SUBAGENTS_TEMP_ROOT?.trim();
  if (configured) return join(resolve(configured), "async-subagent-runs");
  const clean = (v: string) => v.trim().replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "") || "unknown";
  let scope: string | undefined;
  if (typeof getuid === "function") scope = `uid-${getuid()}`;
  else {
    const name = env.USERNAME || env.USER || env.LOGNAME || (() => { try { return userInfo().username; } catch { return ""; } })();
    if (name) scope = `user-${clean(name)}`;
    else {
      const home = env.USERPROFILE ?? env.HOME;
      scope = home ? `home-${clean(home)}` : "shared";
    }
  }
  return join(base, `pi-subagents-${scope}`, "async-subagent-runs");
}


/** The last lines of a run dir's output-0.log, used while the session file is not written yet. */
function fallbackLog(runDir: string): string[] {
  const logPath = join(runDir, "output-0.log");
  if (!existsSync(logPath)) return [];
  try {
    const text = readFileSync(logPath, "utf8").trim();
    return text ? text.split("\n").slice(-30) : [];
  } catch {
    return [];
  }
}

/** The transcript pane content of one node: its session file, else its output log, else its task. */
export function loadTranscript(node: SwarmNode): string[] {
  if (node.note !== undefined) return [node.note];
  const live = node.sessionFile ? readSessionTranscript(node.sessionFile) : [];
  if (live.length > 0) return live;
  const log = node.runDir ? fallbackLog(node.runDir) : [];
  if (log.length > 0) return log;
  return node.task.trim() ? [`› ${node.task.trim()}`] : [];
}

/** Changes whenever the transcript source changes, so the rail re-reads it only then. Empty when nothing is on disk. */
export function transcriptStamp(node: SwarmNode): string {
  const parts: string[] = [];
  const stat = (file: string) => {
    try {
      const st = statSync(file);
      parts.push(`${st.mtimeMs}:${st.size}`);
    } catch {
      parts.push("-");
    }
  };
  if (node.sessionFile) stat(node.sessionFile);
  if (node.runDir) stat(join(node.runDir, "output-0.log"));
  return parts.join("|");
}

const ROLE_OF = (kind: WatchNode["kind"], useLeads: boolean, depth: number): AgentRole =>
  useLeads && depth === 1 && kind === "lead" ? "LEAD" : "DEV";

function nameOf(info: WatchNode["info"]): string {
  const base = info.agent ?? info.runId.slice(0, 8);
  return info.label && info.label !== base ? `${base} · ${info.label}` : base;
}

/** Finished runs stay on the rail for an hour after their last change; older ones show only under live or problem subtrees. */
export const RECENT_DONE_MS = 60 * 60_000;

function onRail(n: WatchNode): boolean {
  return n.subtreeActive || n.subtreeProblem || (n.ownAgeMs ?? 0) < RECENT_DONE_MS;
}

/** Maps watcher nodes to rail rows. Workflow containers are unwrapped so workers sit directly under the Manager. */
function mapNodes(forest: readonly WatchNode[], parentId: string, depth: number, useLeads: boolean, out: SwarmNode[]): void {
  for (const n of forest) {
    if (!onRail(n)) continue;
    if (n.info.kind === "workflow") {
      mapNodes(n.children, parentId, depth, useLeads, out);
      continue;
    }
    const d = Math.min(2, depth);
    out.push({
      id: n.id,
      parentId,
      name: nameOf(n.info),
      role: ROLE_OF(n.info.kind, useLeads, d),
      depth: d,
      state: n.state,
      stallKind: n.stallKind,
      ownAgeMs: n.ownAgeMs,
      tokens: n.tokens,
      subtreeTokens: 0,
      workers: 0,
      model: "",
      task: n.info.task ?? n.info.label ?? "",
      sessionFile: n.info.sessionFile,
    });
    mapNodes(n.children, n.id, depth + 1, useLeads, out);
  }
}

/** Fills subtreeTokens and workers bottom-up: a row's values cover itself and all of its descendants. */
function rollUp(nodes: SwarmNode[]): void {
  const byId = new Map(nodes.map((n) => [n.id, n] as const));
  for (const n of nodes) {
    let ancestor = n.parentId ? byId.get(n.parentId) : undefined;
    let guard = 0;
    while (ancestor && guard++ < 64) {
      ancestor.workers += 1;
      ancestor.subtreeTokens += n.tokens ?? 0;
      ancestor = ancestor.parentId ? byId.get(ancestor.parentId) : undefined;
    }
  }
  for (const n of nodes) n.subtreeTokens += n.tokens ?? 0;
}

/**
 * Builds the rail rows from a watcher forest. The Manager is the synthetic root (depth 0); every run is a row below it,
 * in forest order (parents before children).
 */
export function railNodes(forest: readonly WatchNode[], opts: { leadsMode: boolean; managerModel?: string; runsRoot?: string }): SwarmNode[] {
  const rows: SwarmNode[] = [];
  const useLeads = opts.leadsMode || forest.some((r) => r.children.length > 0);
  mapNodes(forest, "mgr", 1, useLeads, rows);
  if (opts.runsRoot) for (const r of rows) r.runDir = join(opts.runsRoot, r.id);
  rollUp(rows);
  const active = rows.some((r) => isActiveState(r.state));
  const manager: SwarmNode = {
    id: "mgr",
    name: "Manager",
    role: "MGR",
    depth: 0,
    state: active ? "working" : "idle",
    subtreeTokens: 0,
    workers: rows.length,
    model: opts.managerModel ?? "",
    task: rows.length > 0 ? `Coordinating ${rows.length} agent(s)` : "Idle (no active subagents)",
    note:
      rows.length > 0
        ? `Active/recent subagents: ${rows.length}`
        : "No subagents running yet. Spawn subagents or toggle /leads on|off.",
  };
  for (const r of rows) if (r.parentId === "mgr") manager.subtreeTokens += r.subtreeTokens;
  return [manager, ...rows];
}

/** True for states where the run still does work (the rail selects these first). */
export function isActiveState(state: RailState): boolean {
  return state === "working" || state === "tool" || state === "waiting-child" || state === "stalled";
}

/**
 * One watcher scan of the run dirs, mapped to rail rows. Same reads and classification as the swarm watcher,
 * so the rail and the watch notices always agree on a node's state.
 */
export function scanRailNodes(
  runsRoot: string,
  cache: ScanCache,
  opts: { leadsMode: boolean; managerModel?: string },
  now: number = Date.now(),
): SwarmNode[] {
  const { runs } = scanRuns(runsRoot, cache);
  const forest = buildForest(runs, liveEnv(() => now));
  return railNodes(forest, { ...opts, runsRoot });
}

/**
 * Filters nodes by query (name, role, model, state, task) while preserving ancestor nodes
 * so the hierarchy remains readable.
 */
export function filterSwarmNodes(nodes: readonly SwarmNode[], query: string): SwarmNode[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...nodes];

  const byId = new Map(nodes.map((n) => [n.id, n]));
  const keep = new Set<string>();

  for (const n of nodes) {
    const hay = `${n.name} ${n.role} ${n.model} ${n.state} ${n.task}`.toLowerCase();
    if (hay.includes(q)) {
      let cur: SwarmNode | undefined = n;
      while (cur) {
        keep.add(cur.id);
        cur = cur.parentId ? byId.get(cur.parentId) : undefined;
      }
    }
  }
  return nodes.filter((n) => keep.has(n.id));
}

export function layerCount(nodes: readonly SwarmNode[], leadsMode: boolean): number {
  const maxDepth = nodes.reduce((m, n) => Math.max(m, n.depth), 1);
  return Math.max(leadsMode ? 4 : 3, maxDepth + 1);
}
