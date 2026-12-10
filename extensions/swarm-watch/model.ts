// Pure watcher logic over pi-subagents run dirs: scan, link parents, classify, notify.
// I/O is limited to scanRuns (reads run dirs) and liveEnv (boot id, pid probe). Everything else
// takes "now" and pid liveness from Env, so tests inject them.
import fs from 'node:fs';
import path from 'node:path';
import { formatAge, noticeText } from './format.ts';

type Kind = 'lead' | 'worker' | 'workflow' | 'run';
type NodeState = 'working' | 'tool' | 'waiting-child' | 'idle' | 'stalled' | 'dead' | 'orphaned' | 'done' | 'failed';
type StallKind = 'model' | 'tool' | 'children';
// What a notice is about. Other states never notify.
export type NoticeClass = 'dead' | 'orphaned' | `stalled-${StallKind}`;

export interface Env {
  now: number;
  bootId?: string;
  pidAlive(pid: number, bootId?: string): boolean;
  // A running model with no progress event (message, turn, tool) for this long is stalled-model.
  streamStallMs: number;
  // An open tool call older than this is stalled-tool, unless the call carries its own timeout.
  toolStallMs: number;
  // A node waiting on children is stalled-children when nothing under it changed for this long.
  childQuietMs: number;
  // Live child processes of a pid (a lead's blocking workers run as its child processes and leave no async run dir).
  // Optional: without it, an open subagent call with no visible children falls back to the tool limit.
  liveDescendants?(pid: number): number;
}

interface ToolInfo {
  name: string;
  preview: string;
  sinceMs?: number;
  timeoutMs?: number;
}

export interface RunInfo {
  runId: string;
  parentId?: string;
  mode: string;
  agent?: string;
  label?: string;
  state: string;
  kind: Kind;
  pid?: number;
  bootId?: string;
  startedAt?: number;
  lastChangeMs: number;
  parentState?: string;
  sessionFile?: string;
  // The session that launched this run (status.json sessionId): notices go only to that session.
  ownerSession?: string;
  cwd?: string;
  task?: string;
  branch?: string;
  worktree?: string;
  currentTool?: ToolInfo;
  streamMs?: number;
  streamType?: string;
  lastEventMs?: number;
  tokens?: number;
  turnCount?: number;
  toolCount?: number;
  childIds: string[];
  resumeRefused: boolean;
}

export interface Node {
  id: string;
  parentId?: string;
  agent?: string;
  label?: string;
  state: NodeState;
  stallKind?: StallKind;
  reason?: string;
  activity: string;
  ownAgeMs: number;
  subtreeAgeMs: number;
  tokens?: number;
  pidAlive?: boolean;
  childrenAlive: number;
  subtreeActive: boolean;
  subtreeProblem: boolean;
  rank: number;
  depth: number;
  info: RunInfo;
  children: Node[];
}

interface Notice { key: string; runId: string; cls: NoticeClass; text: string }

const ACTIVE_STATES: ReadonlySet<string> = new Set(['running', 'queued', 'starting', 'paused', 'pending']);
const DONE_STATES: ReadonlySet<string> = new Set(['complete', 'completed', 'done', 'success']);
const ERROR_STATES: ReadonlySet<string> = new Set(['failed', 'error', 'stopped', 'aborted', 'cancelled']);
const BAD_PARENT: ReadonlySet<string> = new Set(['stopped', 'failed', 'error', 'aborted', 'cancelled']);
// Progress events of the model and its tools (verified on real events.jsonl: observedAt on each).
const PROGRESS_TYPES: ReadonlySet<string> = new Set(['message_start', 'message_update', 'message_end', 'turn_start', 'turn_end', 'tool_execution_start', 'tool_execution_update', 'tool_execution_end']);
// Display order (also the precedence of states): dead, orphaned, stalled (tool, model, children), failed, then work
// in progress (tool, working, waiting-child), idle, done. Problems first, so a subtree shows its worst child first.
const RANK: Record<NodeState, number> = { dead: 0, orphaned: 1, stalled: 2, failed: 3, tool: 4, working: 4, 'waiting-child': 4, idle: 5, done: 6 };
const TAIL_BYTES = 64 * 1024;
const PREVIEW_CHARS = 60;
const SUBAGENT_TOOL = 'subagent';
const WAIT_TOOLS = new Set([SUBAGENT_TOOL, 'bg_wait']);

type Rec = Record<string, unknown>;

const isRec = (v: unknown): v is Rec => typeof v === 'object' && v !== null && !Array.isArray(v);
function str(r: Rec | undefined, k: string): string | undefined {
  const v = r?.[k];
  return typeof v === 'string' && v.length > 0 ? v : undefined;
}
function num(r: Rec | undefined, k: string): number | undefined {
  const v = r?.[k];
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}
function rec(r: Rec | undefined, k: string): Rec | undefined {
  const v = r?.[k];
  return isRec(v) ? v : undefined;
}
function recs(r: Rec | undefined, k: string): Rec[] {
  const v = r?.[k];
  return Array.isArray(v) ? (v as unknown[]).filter(isRec) : [];
}

const isActive = (state: string): boolean => ACTIVE_STATES.has(state);

// ---------- scanning ----------

// What the tail of events.jsonl says about an active run.
interface Tail {
  openTool: ToolInfo | null;
  streamMs?: number;
  streamType?: string;
  lastEventMs?: number;
}

interface CacheEntry {
  mtimeMs: number;
  size: number;
  rec: Rec;
  task?: string;
  // When status.json was last looked at, and whether resume-refused.json was there then: both answers are reused
  // for a terminal run until TERMINAL_RECHECK_MS passes.
  checkedAt: number;
  resumeRefused: boolean;
  eventsStamp?: string;
  tail?: Tail;
}

interface ScanCache { entries: Map<string, CacheEntry> }
interface ScanResult { runs: RunInfo[]; cache: ScanCache }

export function newScanCache(): ScanCache {
  return { entries: new Map() };
}

export function scanRuns(runsRoot: string, cache: ScanCache = newScanCache(), now: number = Date.now()): ScanResult {
  const found = new Map<string, CacheEntry>();
  const active = activeRunIds(runsRoot);
  for (const id of runDirs(runsRoot)) {
    const recheck = active === undefined ? undefined : active.has(id);
    const entry = loadEntry(path.join(runsRoot, id), cache.entries.get(id), now, recheck);
    if (entry) found.set(id, entry);
  }
  cache.entries = found;
  for (const [id, e] of found) refreshTail(path.join(runsRoot, id), e);

  const infos = new Map<string, RunInfo>();
  for (const [id, e] of found) infos.set(id, baseInfo(id, e));
  const bySession = new Map<string, string>();
  for (const info of infos.values()) {
    if (info.mode !== 'workflow' && info.sessionFile) bySession.set(info.sessionFile, info.runId);
  }
  for (const info of infos.values()) {
    const r = found.get(info.runId)?.rec;
    if (!r) continue;
    const parentId = linkParent(info.runId, r, infos, bySession);
    if (parentId === undefined) continue;
    info.parentId = parentId;
    const parent = infos.get(parentId);
    const parentRec = found.get(parentId)?.rec;
    if (parent && parent.mode === 'workflow' && parentRec) {
      const stopped = rec(parentRec, 'workflow')?.stopCause !== undefined && !isActive(parent.state);
      info.parentState = stopped ? 'stopped' : parent.state;
    }
  }
  for (const info of infos.values()) {
    if (info.parentId) infos.get(info.parentId)?.childIds.push(info.runId);
  }
  for (const info of infos.values()) {
    const parentMode = info.parentId ? infos.get(info.parentId)?.mode : undefined;
    info.kind = kindOf(info, parentMode);
    info.resumeRefused = found.get(info.runId)?.resumeRefused ?? false;
    const own = found.get(info.runId)?.rec;
    if (own && info.childIds.length > 1) info.childIds = sortChildren(info.childIds, own, infos);
  }
  return { runs: [...infos.values()], cache };
}

function runDirs(root: string): string[] {
  try {
    return fs
      .readdirSync(root, { withFileTypes: true })
      .filter((d) => d.isDirectory() && !d.name.startsWith('.'))
      .map((d) => d.name)
      .sort();
  } catch {
    return [];
  }
}

// A run in a terminal state never writes status.json again, but the scan runs on every rail tick (1.5 s) and the run
// folder keeps every run ever made (460 on 2026-12-04, all complete or failed): two stats per run per scan measured
// 600-1500 syscalls a second on an idle session, growing with every run. pi-subagents writes a marker file per live
// run into .active-runs (it holds the one running run today), so a terminal run that is not in there is not stat'ed
// at all.
export const ACTIVE_RUN_INDEX_DIR = '.active-runs';
// Without a readable index (another caller, a folder pi-subagents has not touched yet) a terminal run is re-checked
// this often instead, so a resumed run still shows up as running.
export const TERMINAL_RECHECK_MS = 15_000;

/** Ids of the runs pi-subagents marks as active, or undefined when the index cannot be read. */
function activeRunIds(runsRoot: string): Set<string> | undefined {
  try {
    return new Set(fs.readdirSync(path.join(runsRoot, ACTIVE_RUN_INDEX_DIR)));
  } catch {
    return undefined;
  }
}

function isTerminalEntry(e: CacheEntry): boolean {
  const state = str(e.rec, 'state') ?? '';
  return !isActive(state);
}

// Re-read status.json only when its mtime or size changed. A partial (mid-write) JSON keeps the old entry.
// A terminal run is not stat'ed at all unless the active-run index lists it (a resumed run) or, with no index, its
// cache entry is TERMINAL_RECHECK_MS old.
function loadEntry(
  dir: string,
  old: CacheEntry | undefined,
  now: number,
  recheck: boolean | undefined,
): CacheEntry | undefined {
  if (old && isTerminalEntry(old)) {
    if (recheck === false) return old;
    if (recheck === undefined && now - old.checkedAt < TERMINAL_RECHECK_MS) return old;
  }
  const file = path.join(dir, 'status.json');
  let st: fs.Stats;
  try {
    st = fs.statSync(file);
  } catch {
    return undefined;
  }
  const resumeRefused = fs.existsSync(path.join(dir, 'resume-refused.json'));
  if (old && old.mtimeMs === st.mtimeMs && old.size === st.size) {
    old.checkedAt = now;
    old.resumeRefused = resumeRefused;
    return old;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch {
    if (!old) return undefined;
    old.checkedAt = now;
    old.resumeRefused = resumeRefused;
    return old;
  }
  if (!isRec(parsed)) {
    if (!old) return undefined;
    old.checkedAt = now;
    old.resumeRefused = resumeRefused;
    return old;
  }
  return {
    mtimeMs: st.mtimeMs,
    size: st.size,
    rec: parsed,
    task: readTask(dir, parsed),
    checkedAt: now,
    resumeRefused,
    eventsStamp: old?.eventsStamp,
    tail: old?.tail,
  };
}

// Only active runs have a tail; it is read only when events.jsonl changed.
function refreshTail(dir: string, e: CacheEntry): void {
  if (!isActive(str(e.rec, 'state') ?? '')) return;
  const file = path.join(dir, 'events.jsonl');
  let st: fs.Stats;
  try {
    st = fs.statSync(file);
  } catch {
    return;
  }
  const stamp = `${st.mtimeMs}:${st.size}`;
  if (stamp === e.eventsStamp) return;
  e.tail = readTail(file);
  e.eventsStamp = stamp;
}

function readTask(dir: string, r: Rec): string | undefined {
  const s0 = recs(r, 'steps')[0];
  const agent = str(s0, 'agent') ?? str(r, 'agent');
  const runId = str(r, 'runId') ?? path.basename(dir);
  const artifacts = str(r, 'artifactsDir');
  const candidates: Array<string | undefined> = [];
  if (artifacts && agent) candidates.push(readInput(path.join(artifacts, `${runId}_${agent}_input.md`)));
  candidates.push(str(s0, 'description'), str(s0, 'sessionName'));
  for (const c of candidates) {
    if (!c || c.startsWith('[prompt redacted]')) continue;
    const text = c.replace(/^#.*\n+/, '').replace(/\s+/g, ' ').trim();
    if (text) return text.slice(0, 300);
  }
  return undefined;
}

function readInput(file: string): string | undefined {
  try {
    return fs.readFileSync(file, 'utf8').slice(0, 4096);
  } catch {
    return undefined;
  }
}

// Reads the last TAIL_BYTES of events.jsonl: the open tool call (start with no end), the last progress
// event, and the last event of any kind. Timestamps are observedAt (agent events) or ts (subagent.* events).
function readTail(file: string): Tail {
  const tail: Tail = { openTool: null };
  let fd: number | undefined;
  try {
    fd = fs.openSync(file, 'r');
    const size = fs.fstatSync(fd).size;
    const start = Math.max(0, size - TAIL_BYTES);
    const buf = Buffer.alloc(size - start);
    fs.readSync(fd, buf, 0, buf.length, start);
    const lines = buf.toString('utf8').split('\n');
    if (start > 0) lines.shift();
    const open = new Map<string, ToolInfo>();
    for (const line of lines) {
      if (!line) continue;
      let ev: unknown;
      try {
        ev = JSON.parse(line);
      } catch {
        continue;
      }
      if (!isRec(ev)) continue;
      const type = str(ev, 'type');
      if (!type) continue;
      const ts = num(ev, 'observedAt') ?? num(ev, 'ts');
      if (ts !== undefined) {
        tail.lastEventMs = ts;
        if (PROGRESS_TYPES.has(type)) {
          tail.streamMs = ts;
          tail.streamType = type;
        }
      }
      const id = str(ev, 'toolCallId');
      if (!id) continue;
      if (type === 'tool_execution_start') open.set(id, toolOf(ev, ts));
      else if (type === 'tool_execution_end') open.delete(id);
    }
    for (const t of open.values()) tail.openTool = t;
    return tail;
  } catch {
    return tail;
  } finally {
    if (fd !== undefined) fs.closeSync(fd);
  }
}

// The bash tool takes timeout in seconds (pi-coding-agent bash.js: timeout * 1000 ms), so args.timeout is seconds.
function toolOf(ev: Rec, startedMs: number | undefined): ToolInfo {
  const args = rec(ev, 'args');
  const seconds = num(args, 'timeout');
  return {
    name: str(ev, 'toolName') ?? 'tool',
    preview: previewOf(args),
    sinceMs: startedMs,
    ...(seconds !== undefined && seconds > 0 ? { timeoutMs: seconds * 1000 } : {}),
  };
}

function previewOf(args: Rec | undefined): string {
  const v = str(args, 'command') ?? str(args, 'path') ?? str(args, 'pattern') ?? str(args, 'query') ?? str(args, 'url');
  return (v?.split('\n')[0] ?? '').slice(0, PREVIEW_CHARS);
}

// Total tokens: status.json totalTokens, else the sum over steps.
function tokensOf(r: Rec): number | undefined {
  const top = num(rec(r, 'totalTokens'), 'total');
  if (top !== undefined) return top;
  const parts = recs(r, 'steps').map((s) => num(rec(s, 'tokens'), 'total'));
  const known = parts.filter((n): n is number => n !== undefined);
  return known.length ? known.reduce((a, b) => a + b, 0) : undefined;
}

function baseInfo(id: string, e: CacheEntry): RunInfo {
  const r = e.rec;
  const s0 = recs(r, 'steps')[0];
  const mode = str(r, 'mode') ?? 'single';
  const state = str(r, 'state') ?? '';
  const agent = mode === 'workflow' ? str(rec(rec(r, 'workflow'), 'resource'), 'name') : (str(r, 'agent') ?? str(s0, 'agent'));
  const label = mode === 'workflow' ? undefined : (str(r, 'workflowKey') ?? str(s0, 'workflowKey') ?? str(s0, 'label'));
  const times = [num(r, 'lastActivityAt'), num(r, 'lastUpdate'), num(r, 'endedAt'), num(r, 'startedAt')];
  const known = times.filter((t): t is number => t !== undefined);
  const worktreeFallback = /~\/src\/dev\/[\w.-]+/.exec(e.task ?? '')?.[0];
  const branchFallback = /\bbranch\s+`?([\w./-]+)/i.exec(e.task ?? '')?.[1];
  const statusTool = str(r, 'currentTool');
  const tail = isActive(state) ? e.tail : undefined;
  return {
    runId: id,
    mode,
    agent,
    label,
    state,
    kind: 'run',
    pid: num(r, 'pid'),
    bootId: str(r, 'bootId'),
    startedAt: num(r, 'startedAt'),
    lastChangeMs: known.length ? Math.max(...known) : 0,
    sessionFile: str(r, 'sessionFile') ?? str(s0, 'sessionFile'),
    ownerSession: str(r, 'sessionId'),
    cwd: str(r, 'cwd'),
    task: mode === 'workflow' ? undefined : e.task,
    branch: str(s0, 'branch') ?? branchFallback,
    worktree: str(s0, 'worktreePath') ?? worktreeFallback,
    currentTool: isActive(state)
      ? (tail?.openTool ?? (statusTool ? { name: statusTool, preview: '', sinceMs: num(r, 'currentToolStartedAt') } : undefined))
      : undefined,
    streamMs: tail?.streamMs,
    streamType: tail?.streamType,
    lastEventMs: tail?.lastEventMs,
    tokens: tokensOf(r),
    turnCount: num(r, 'turnCount') ?? num(s0, 'turnCount'),
    toolCount: num(r, 'toolCount'),
    childIds: [],
    resumeRefused: false,
  };
}

// Parent = the run named by parentWorkflowRunId (when that dir exists), else the run whose session file
// is this run's sessionId (a workflow started by a lead), else root (top-level, owned by the manager session).
function linkParent(id: string, r: Rec, infos: Map<string, RunInfo>, bySession: Map<string, string>): string | undefined {
  const raw = str(r, 'parentWorkflowRunId') ?? str(recs(r, 'steps')[0], 'parentWorkflowRunId');
  if (raw && raw !== id && infos.has(raw)) return raw;
  const cand = bySession.get(str(r, 'sessionId') ?? '');
  return cand && cand !== id ? cand : undefined;
}

function kindOf(info: RunInfo, parentMode: string | undefined): Kind {
  if (info.mode === 'workflow') return 'workflow';
  const agent = (info.agent ?? '').toLowerCase();
  if (agent.includes('lead')) return 'lead';
  if (agent.includes('worker')) return 'worker';
  return parentMode === 'workflow' ? 'lead' : 'run';
}

// Children in the order the parent lists them (steps, then workflowChildren); unlisted ones last, by start time.
function sortChildren(childIds: string[], parentRec: Rec, infos: Map<string, RunInfo>): string[] {
  const listed = [
    ...recs(parentRec, 'steps').map((s) => str(s, 'runId')),
    ...recs(rec(parentRec, 'workflowChildren'), 'children').map((c) => str(c, 'runId')),
  ];
  const rank = (id: string): number => {
    const i = listed.indexOf(id);
    return i < 0 ? Number.MAX_SAFE_INTEGER : i;
  };
  return [...childIds].sort((a, b) => rank(a) - rank(b) || (infos.get(a)?.startedAt ?? 0) - (infos.get(b)?.startedAt ?? 0));
}

// ---------- tree and classification ----------

export function buildForest(runs: RunInfo[], env: Env): Node[] {
  const byId = new Map(runs.map((r) => [r.runId, r] as const));
  const roots = runs.filter((r) => r.parentId === undefined || !byId.has(r.parentId));
  const seen = new Set<string>();
  const build = (info: RunInfo, depth: number): Node => {
    seen.add(info.runId);
    const children: Node[] = [];
    for (const id of info.childIds) {
      const child = byId.get(id);
      if (child && !seen.has(id)) children.push(build(child, depth + 1));
    }
    return nodeOf(info, depth, children, env);
  };
  return roots.map((r) => build(r, 0));
}

type Verdict = { state: NodeState; stallKind?: StallKind; reason?: string };

function nodeOf(info: RunInfo, depth: number, children: Node[], env: Env): Node {
  const ownAgeMs = Math.max(0, env.now - info.lastChangeMs);
  const childAgeMs = Math.min(...children.map((c) => c.subtreeAgeMs));
  const subtreeAgeMs = Math.min(ownAgeMs, childAgeMs);
  const childrenAlive = children.filter((c) => isActive(c.info.state)).length;
  const pidAlive = info.pid !== undefined && isActive(info.state) ? env.pidAlive(info.pid, info.bootId) : undefined;
  const v = verdictOf(info, env, { alive: childrenAlive, quietMs: childAgeMs, subtreeAgeMs }, pidAlive);
  return {
    id: info.runId,
    parentId: info.parentId,
    agent: info.agent,
    label: info.label,
    state: v.state,
    stallKind: v.stallKind,
    reason: v.reason,
    activity: activityOf(info, env.now, childrenAlive),
    ownAgeMs,
    subtreeAgeMs,
    tokens: info.tokens,
    pidAlive,
    childrenAlive,
    subtreeActive: isActive(info.state) || children.some((c) => c.subtreeActive),
    subtreeProblem: isProblem(v.state) || children.some((c) => c.subtreeProblem),
    rank: Math.min(RANK[v.state], ...children.map((c) => c.rank)),
    depth,
    info,
    children,
  };
}

const isProblem = (s: NodeState): boolean => s === 'dead' || s === 'orphaned' || s === 'stalled';

// Active node, first match wins: dead, orphaned, stalled-tool, tool, stalled-children, waiting-child, stalled-model,
// working, idle. A subagent tool call with live children is a wait, not a tool.
function verdictOf(info: RunInfo, env: Env, kids: { alive: number; quietMs: number; subtreeAgeMs: number }, pidAlive: boolean | undefined): Verdict {
  const s = info.state;
  if (DONE_STATES.has(s)) return { state: 'done' };
  if (ERROR_STATES.has(s)) return { state: 'failed' };
  if (!isActive(s)) return { state: 'idle' };
  const dead = deadReasonOf(info, env, pidAlive);
  if (dead !== undefined) return { state: 'dead', reason: dead };
  const orphan = orphanedReasonOf(info, env, kids.subtreeAgeMs);
  if (orphan !== undefined) return { state: 'orphaned', reason: orphan };
  // A blocking subagent / bg_wait call waits for workers that have no async run dir of their own: while the lead's
  // process still has live child processes, it is waiting on them, not stuck in a tool.
  const t = info.currentTool;
  const waitTool = t !== undefined && WAIT_TOOLS.has(t.name.toLowerCase());
  if (waitTool && kids.alive === 0 && info.pid !== undefined && (env.liveDescendants?.(info.pid) ?? 0) > 0) {
    return { state: 'waiting-child' };
  }
  const tool = ownTool(info, kids.alive);
  if (tool) {
    const age = env.now - (tool.sinceMs ?? info.lastChangeMs);
    const limit = tool.timeoutMs ?? env.toolStallMs;
    if (age > limit) {
      return { state: 'stalled', stallKind: 'tool', reason: `open tool ${toolText(tool)} for ${formatAge(age)} (limit ${formatAge(limit)})` };
    }
    return { state: 'tool' };
  }
  if (kids.alive > 0) {
    if (kids.quietMs > env.childQuietMs) {
      return { state: 'stalled', stallKind: 'children', reason: `no change under this node for ${formatAge(kids.quietMs)}; ${kids.alive} children alive` };
    }
    return { state: 'waiting-child' };
  }
  if (s === 'running') {
    const gap = env.now - (info.streamMs ?? info.lastEventMs ?? info.lastChangeMs);
    if (gap > env.streamStallMs) return { state: 'stalled', stallKind: 'model', reason: `no model or tool progress for ${formatAge(gap)}` };
    return { state: 'working' };
  }
  return { state: 'idle' };
}

// A subagent tool call with live children is a wait for them, not a tool of its own.
function ownTool(info: RunInfo, aliveChildren: number): ToolInfo | undefined {
  const t = info.currentTool;
  return t && !(t.name.toLowerCase() === SUBAGENT_TOOL && aliveChildren > 0) ? t : undefined;
}

const toolText = (t: ToolInfo): string => `${t.name.toLowerCase()}${t.preview ? `: ${t.preview}` : ''}`;

// DEAD: the pid is gone for this boot, or the run belongs to another boot. A stopped parent alone is not death.
function deadReasonOf(info: RunInfo, env: Env, pidAlive: boolean | undefined): string | undefined {
  const why: string[] = [];
  if (pidAlive === false) why.push(`pid ${info.pid} is gone`);
  if (info.bootId && env.bootId && info.bootId !== env.bootId) {
    why.push(`run belongs to boot ${info.bootId.slice(0, 8)}, current boot is ${env.bootId.slice(0, 8)}`);
  }
  return why.length ? why.join('; ') : undefined;
}

// ORPHANED: active run, parent workflow stopped, no own or subtree activity beyond the stall threshold.
function orphanedReasonOf(info: RunInfo, env: Env, subtreeAgeMs: number): string | undefined {
  if (!info.parentState || !BAD_PARENT.has(info.parentState)) return undefined;
  if (subtreeAgeMs <= env.childQuietMs) return undefined;
  return `parent workflow ${(info.parentId ?? '').slice(0, 8)} stopped and no activity for ${formatAge(subtreeAgeMs)}`;
}

function activityOf(info: RunInfo, now: number, aliveChildren: number): string {
  const s = info.state;
  if (DONE_STATES.has(s)) return 'done';
  if (s === 'failed' || s === 'error') return 'failed';
  if (ERROR_STATES.has(s)) return 'stopped';
  if (!isActive(s)) return `state ${s || '?'}`;
  const t = ownTool(info, aliveChildren);
  if (t) return `${toolText(t)}${t.sinceMs !== undefined ? ` (open ${formatAge(now - t.sinceMs)})` : ''}`;
  if (aliveChildren > 0) return `waiting for ${aliveChildren} children`;
  if (s === 'paused') return 'paused';
  return info.streamType === 'message_update' ? 'streaming' : 'thinking';
}

// ---------- notifications ----------

function noticeClassOf(n: Node): NoticeClass | undefined {
  if (n.state === 'dead') return 'dead';
  if (n.state === 'orphaned') return 'orphaned';
  if (n.state === 'stalled' && n.stallKind) return `stalled-${n.stallKind}`;
  return undefined;
}

// Notice on entering a problem class from a different state; nothing while it stays there.
// prev maps runId to the state seen on the last scan (a class, or the plain state name). Pure: the caller keeps nextMap.
export function notify(nodes: Node[], prev: ReadonlyMap<string, string>): { notices: Notice[]; nextMap: Map<string, string> } {
  const nextMap = new Map<string, string>();
  const notices: Notice[] = [];
  for (const n of flatten(nodes)) {
    const runId = n.info.runId;
    const cls = noticeClassOf(n);
    nextMap.set(runId, cls ?? n.state);
    if (cls && prev.get(runId) !== cls) {
      notices.push({ key: `${runId}:${cls}`, runId, cls, text: noticeText(n, cls) });
    }
  }
  return { notices, nextMap };
}

// ---------- live environment (the only place that touches the clock, boot id and processes) ----------

export function liveEnv(clock: () => number = Date.now): Env {
  const bootId = readBootId();
  return {
    now: clock(),
    bootId,
    streamStallMs: 8 * 60e3,
    toolStallMs: 45 * 60e3,
    childQuietMs: 20 * 60e3,
    pidAlive: (pid, boot) => {
      if (boot && bootId && boot !== bootId) return false;
      return kill0(pid);
    },
    liveDescendants: (pid) => countDescendants(pid),
  };
}

// Live descendants of pid from /proc (ppid links), counted once per call; 0 when /proc cannot be read.
export function countDescendants(pid: number, readProc: () => Array<[number, number]> = procParents): number {
  const kids = new Map<number, number[]>();
  for (const [p, pp] of readProc()) {
    const list = kids.get(pp);
    if (list) list.push(p);
    else kids.set(pp, [p]);
  }
  let n = 0;
  const stack = [...(kids.get(pid) ?? [])];
  while (stack.length > 0) {
    const p = stack.pop() as number;
    n += 1;
    stack.push(...(kids.get(p) ?? []));
  }
  return n;
}

export function procParents(): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  let names: string[];
  try {
    names = fs.readdirSync('/proc');
  } catch {
    return out;
  }
  for (const name of names) {
    if (!/^[0-9]+$/.test(name)) continue;
    try {
      const stat = fs.readFileSync(`/proc/${name}/stat`, 'utf8');
      const after = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      out.push([Number(name), Number(after[1])]);
    } catch {
      // the process ended while we looked
    }
  }
  return out;
}

function readBootId(): string | undefined {
  try {
    return fs.readFileSync('/proc/sys/kernel/random/boot_id', 'utf8').trim() || undefined;
  } catch {
    return undefined;
  }
}

// Signal 0 probes existence; EPERM means the process exists but belongs to someone else.
function kill0(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return (e as NodeJS.ErrnoException).code === 'EPERM';
  }
}

export function flatten(nodes: Node[]): Node[] {
  return nodes.flatMap((n) => [n, ...flatten(n.children)]);
}
