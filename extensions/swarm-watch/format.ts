// Pure text rendering for swarm-watch: compact ages, token counts, notice text, status table.
import type { Node, NoticeClass } from './model.ts';
import { flatten } from './model.ts';

type Only = 'problems' | 'active' | 'all';

interface TableOpts {
  root?: string;
  only?: Only;
}

const LABEL_MAX = 40;
const AGENT_MAX = 24;
const HEADER = ['ID', 'AGENT', 'LABEL', 'STATE', 'ACTIVITY', 'OWN', 'SUBTREE', 'TOKENS', 'PID'];

// 45s, 12m, 2h05m, 1d3h
export function formatAge(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h${String(m % 60).padStart(2, '0')}m`;
  return `${Math.floor(h / 24)}d${h % 24}h`;
}

// 812, 81k, 1.2M
export function formatTokens(n: number | undefined): string {
  if (n === undefined) return '-';
  if (n < 1000) return String(n);
  if (n < 1e6) return `${Math.round(n / 1000)}k`;
  return `${(n / 1e6).toFixed(1)}M`;
}

// Three-line-plus notice body. The first line is the headline; the rest is what to look at and what to do next.
export function noticeText(node: Node, cls: NoticeClass): string {
  const i = node.info;
  const id8 = i.runId.slice(0, 8);
  const label = i.label ? ` (${i.label})` : '';
  const task = i.label ?? (i.task ? i.task.slice(0, 80) : '-');
  const next =
    i.sessionFile && !i.resumeRefused
      ? `next: resume ${id8}`
      : `next: relaunch; saved work at ${i.worktree ?? i.cwd ?? i.sessionFile ?? '-'}`;
  return [
    `swarm-watch: ${cls.toUpperCase()} ${i.kind} ${id8} · ${i.agent ?? '-'}${label}`,
    node.reason ?? '',
    `task: ${task}`,
    `branch: ${i.branch ?? '-'}`,
    `worktree: ${i.worktree ?? '-'}`,
    `last activity: ${formatAge(node.ownAgeMs)} ago`,
    next,
  ].join('\n');
}

function resolveRoot(roots: Node[], x: string): Node | string {
  const all = flatten(roots);
  const exact = all.find((n) => n.info.runId === x);
  if (exact) return exact;
  const matches = all.filter((n) => n.info.runId.startsWith(x));
  if (matches.length === 0) return `no run matches ${x}`;
  if (matches.length === 1) return matches[0] as Node;
  const lines = matches.map((n) => `  ${n.info.runId} ${n.info.kind} ${n.info.agent ?? '-'} (${n.info.state})`);
  return [`ambiguous run prefix ${x}:`, ...lines].join('\n');
}

function clip(s: string, max: number): string {
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

// Node state as shown: stalled nodes show their kind (stalled-model, stalled-tool, stalled-children).
function stateCell(n: Node): string {
  return n.state === 'stalled' ? `stalled-${n.stallKind ?? '?'}` : n.state;
}

function pidCell(n: Node): string {
  const pid = n.info.pid;
  if (pid === undefined) return '-';
  return n.pidAlive === false ? `${pid} gone` : String(pid);
}

interface Row {
  cells: string[];
}

function rowsOf(list: Node[], keep: (n: Node) => boolean, base: string, top: boolean, out: Row[]): void {
  const shown = [...list].sort((a, b) => a.rank - b.rank).filter(keep);
  shown.forEach((n, idx) => {
    const last = idx === shown.length - 1;
    const marker = top ? '' : last ? '└─ ' : '├─ ';
    const i = n.info;
    out.push({
      cells: [
        `${base}${marker}${n.id.slice(0, 8)}`,
        clip(n.agent ?? '-', AGENT_MAX),
        clip(n.label ?? i.task ?? '-', LABEL_MAX),
        stateCell(n),
        n.activity,
        formatAge(n.ownAgeMs),
        formatAge(n.subtreeAgeMs),
        formatTokens(n.tokens),
        pidCell(n),
      ],
    });
    const childBase = top ? '' : base + (last ? '   ' : '│  ');
    rowsOf(n.children, keep, childBase, false, out);
  });
}

function emptyMessage(only: Only): string {
  if (only === 'problems') return 'no swarm problems';
  return only === 'all' ? 'no swarm runs' : 'no active swarm runs';
}

// Problems first (dead, orphaned, stalled, failed), then work in progress, idle, done. Done runs show only with only='all'.
export function formatStatusTable(roots: Node[], opts: TableOpts = {}): string {
  const only = opts.only ?? 'active';
  let top = roots;
  if (opts.root) {
    const hit = resolveRoot(roots, opts.root);
    if (typeof hit === 'string') return hit;
    top = [hit];
  }
  const keep = (n: Node): boolean => {
    if (only === 'all') return true;
    return only === 'problems' ? n.subtreeProblem : n.subtreeActive;
  };
  const out: Row[] = [];
  rowsOf(top, keep, '', true, out);
  if (out.length === 0) return emptyMessage(only);
  const table = [HEADER, ...out.map((r) => r.cells)];
  const widths = HEADER.map((_, c) => Math.max(...table.map((row) => (row[c] ?? '').length)));
  return table
    .map((row) => row.map((cell, c) => (c === row.length - 1 ? cell : cell.padEnd(widths[c] ?? 0))).join('  ').trimEnd())
    .join('\n');
}
