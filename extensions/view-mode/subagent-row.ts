// The spawn row of the subagent tool, in chat style C:
//   ▸ name  task (wrapped in full by the text renderer)
//   └ Running in background (ID <run id>)          launch result of an async run
//   └ Done · 7 tools · 8k tok · 19s                 foreground result that carries progress
// The completion of an async run arrives later as a notification, not on this row, so the row keeps its launch state.
// Pure: the view-mode index calls these with the tool args, the call state and the result details.
import type { CallState, Row, Seg, ToolArgs } from "./modes.ts";

export interface SubagentProgress {
  toolCount?: number;
  tokens?: number;
  durationMs?: number;
}

export interface SubagentInfo {
  runId?: string;
  async: boolean;
  progress?: SubagentProgress;
}

const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object" && !Array.isArray(v);
const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : undefined);

/** Run id, async flag and progress from the subagent tool result. Missing fields are left out. */
export function subagentInfo(result: unknown, args: ToolArgs): SubagentInfo {
  const details = isObject(result) && isObject(result.details) ? result.details : {};
  const runId = typeof details.runId === "string" ? details.runId : typeof details.asyncId === "string" ? details.asyncId : undefined;
  const first = Array.isArray(details.results) && isObject(details.results[0]) ? details.results[0] : undefined;
  const p = first && isObject(first.progress) ? first.progress : first && isObject(first.progressSummary) ? first.progressSummary : undefined;
  const progress = p ? { toolCount: num(p.toolCount), tokens: num(p.tokens), durationMs: num(p.durationMs) } : undefined;
  return { runId, async: args.async === true || details.asyncId !== undefined, progress };
}

/** 8000 becomes "8k tok", 950 becomes "950 tok", 1200000 becomes "1.2M tok". */
export function fmtTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M tok`;
  if (n >= 1000) return `${Math.round(n / 1000)}k tok`;
  return `${Math.round(n)} tok`;
}

/** 19000 becomes "19s", 125000 becomes "2m 5s". */
export function fmtDuration(ms: number): string {
  const s = Math.round(ms / 1000);
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`;
}

const seg = (text: string, tone?: Seg["tone"], bold?: boolean): Seg => ({ text, ...(tone ? { tone } : {}), ...(bold ? { bold } : {}) });

// A task in the header: its first line that says what to do, cut to TASK_PREVIEW chars. A task is often pages long,
// and printing it whole filled the screen (operator, 2026-11-26). ctrl+o shows it in full.
export const TASK_PREVIEW = 110;
// Boilerplate first lines the spawner repeats in every task; the preview skips them for the line that differs.
const BOILERPLATE = /^(you are in an isolated|repo:|you are a|work only there|commit on your branch)/i;

export function taskPreview(task: string): { line: string; more: number } {
  const lines = task.split("\n").map((l) => l.trim()).filter(Boolean);
  const pick = lines.find((l) => !BOILERPLATE.test(l)) ?? lines[0] ?? "";
  const cut = pick.length > TASK_PREVIEW ? `${pick.slice(0, TASK_PREVIEW - 1)}…` : pick;
  return { line: cut, more: Math.max(0, lines.length - 1) };
}

const shortModel = (m: unknown): string | undefined =>
  typeof m === "string" && m ? m.replace(/^.*\//, "").replace(/^claude-/, "") : undefined;

interface TaskArg {
  agent?: unknown;
  task?: unknown;
  model?: unknown;
}

// The tasks of a parallel call, also when the model sent the list as a JSON string.
function taskList(args: ToolArgs): TaskArg[] {
  let t: unknown = args.tasks;
  if (typeof t === "string") {
    try {
      t = JSON.parse(t);
    } catch {
      return [];
    }
  }
  return Array.isArray(t) ? (t.filter(isObject) as TaskArg[]) : [];
}

/** The header: ▸ agent · model  first line of the task (+N lines). Expanded (ctrl+o): the task in full. */
export function subagentHeaderRow(args: ToolArgs, state: CallState, pulse = false, expanded = false): Row {
  const glyph = state === "error" ? "error" : state === "ok" ? "success" : pulse ? "muted" : "accent";
  const tasks = taskList(args);
  if (tasks.length > 0) {
    const agents = [...new Set(tasks.map((t) => (typeof t.agent === "string" ? t.agent : "subagent")))];
    const models = [...new Set(tasks.map((t) => shortModel(t.model) ?? shortModel(args.model)).filter(Boolean))];
    const row: Row = [seg("▸ ", glyph), seg(`${tasks.length} tasks`, "text", true), seg(` · ${agents.join(", ")}`, "muted")];
    if (models.length > 0) row.push(seg(` · ${models.join(", ")}`, "dim"));
    return row;
  }
  const task = typeof args.task === "string" ? args.task : "";
  const agent = typeof args.agent === "string" && args.agent !== "" ? args.agent : "subagent";
  const model = shortModel(args.model);
  const row: Row = [seg("▸ ", glyph), seg(agent, "text", true)];
  if (model) row.push(seg(` · ${model}`, "dim"));
  if (expanded) return [...row, seg("  "), seg(task, "text")];
  const p = taskPreview(task);
  row.push(seg("  "), seg(p.line, "text"));
  if (p.more > 0) row.push(seg(`  (+${p.more} lines · ctrl+o)`, "dim"));
  return row;
}

/** One short line per task of a parallel call, under the header. Expanded: each task in full. */
export function subagentTaskRows(args: ToolArgs, expanded = false): Row[] {
  return taskList(args).map((t, i) => {
    const task = typeof t.task === "string" ? t.task : "";
    const agent = typeof t.agent === "string" ? t.agent : "subagent";
    const body = expanded ? task : taskPreview(task).line;
    return [seg(`  ${i + 1}. `, "dim"), seg(agent, "muted"), seg("  "), seg(body, "text")];
  });
}

/** The state line under the header. Its wording follows the call state and the result the call carries. */
export function subagentStateRow(state: CallState, info: SubagentInfo | undefined): Row {
  if (state === "error") return [seg("└ ", "muted"), seg("Failed", "error")];
  if (state === "running") return [seg("└ ", "muted"), seg("Running", "muted")];
  if (info?.async) {
    const id = info.runId ? ` (ID ${info.runId})` : "";
    return [seg("└ ", "muted"), seg(`Running in background${id}`, "muted")];
  }
  const p = info?.progress;
  if (p && p.toolCount !== undefined && p.tokens !== undefined && p.durationMs !== undefined) {
    const tools = `${p.toolCount} tool${p.toolCount === 1 ? "" : "s"}`;
    return [seg("└ ", "muted"), seg(`Done · ${tools} · ${fmtTokens(p.tokens)} · ${fmtDuration(p.durationMs)}`, "success")];
  }
  return [seg("└ ", "muted"), seg("Done", "success")];
}

/** The rows of a subagent call: header and state line. */
export function subagentCallRows(args: ToolArgs, state: CallState, info: SubagentInfo | undefined, pulse = false, expanded = false): Row[] {
  return [subagentHeaderRow(args, state, pulse, expanded), ...subagentTaskRows(args, expanded), subagentStateRow(state, info)];
}
