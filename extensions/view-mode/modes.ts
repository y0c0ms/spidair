// Pure renderers for the view modes, in chat style C (minimal). Each function takes the mode, the tool name, the
// arguments and the result, and returns rows of styled segments. index.ts turns rows into a Text component, so this
// file runs without a TUI. Tones are theme colour names. A segment can carry a hex colour instead of a tone.
//
// Layout. A call is one header line: a glyph, the bold tool name, then every argument as key=value, in full. A
// result is dim and indented two spaces, and index.ts adds one blank line after each block. Quiet hides thinking
// and tool calls completely (final assistant text only). Work keeps the first result lines. Full keeps all of it,
// and adds the body text of edit and write under the header.

import { highlightShell, type ShellTone } from "./shell.ts";

export const VIEW_MODES = ["quiet", "work", "full"] as const;
export type ViewMode = (typeof VIEW_MODES)[number];
export const DEFAULT_VIEW_MODE: ViewMode = "work";

// Collapsed results show their first and last lines (the tail is where a command says how it ended), with a
// "┄ N lines hidden ┄" row between. Work keeps 2 + 2, full 8 + 8. ctrl+o shows up to WORK_EXPANDED_LINES.
export const WORK_HEAD_LINES = 2;
export const WORK_TAIL_LINES = 2;
export const FULL_HEAD_LINES = 8;
export const FULL_TAIL_LINES = 8;
export const WORK_EXPANDED_LINES = 200;
// Full mode shows this many lines of a written file under its header, highlighted; ctrl+o shows the rest.
export const WRITE_PREVIEW_LINES = 8;
// Tools drawn as a card (card.ts): their output is the point. The others are one line (design C).
export const CARD_TOOLS: ReadonlySet<string> = new Set(["bash", "write"]);

const ERROR_MAX = 160;
export const RESULT_INDENT = "  ";
// The blank line after a block. Text draws no line for an empty string, so it holds one space.
export const BLANK_ROW: Row = [{ text: " " }];
export const CALL_MARK = "●";
export const ERROR_MARK = "✗";
export const THINKING_MARK = "∴";
export const PROMPT_MARK = "❯";
// Subagent tool calls draw their glyph in this indigo. It is not a theme token, so it is written as a true colour.
export const SUBAGENT_HEX = "#8F7FE3";
// Arguments that carry whole files or diffs. The header leaves them out, and full mode shows them below it.
const BODY_ARGS: Record<string, readonly string[]> = { edit: ["edits", "oldText", "newText"], write: ["content"] };

export type Tone = ShellTone | "dim" | "muted" | "accent" | "warning" | "toolOutput" | "toolTitle" | "error" | "success" | "toolDiffAdded" | "toolDiffRemoved";
export interface Seg {
  text: string;
  tone?: Tone;
  bold?: boolean;
  // A #rrggbb colour, for colours that are not theme tokens. Wins over tone.
  hex?: string;
  // A background token of the theme: the tint of a changed line, or the brighter tint of a changed word.
  bg?: "toolErrorBg" | "toolSuccessBg" | "searchMatchBg";
}
export type Row = Seg[];
export type ToolArgs = Record<string, unknown>;
// running: no result yet. ok: the result came back. error: the result is an error.
export type CallState = "running" | "ok" | "error";

export interface ToolResultInput {
  // Text content of the result, joined with newlines.
  text: string;
  isError: boolean;
  // The result carries an image block. Set for read of an image file.
  image?: boolean;
}

export interface ResultOptions {
  // State of ctrl+o (app.tools.expand).
  expanded: boolean;
  // Hint text for the expand key, for example "ctrl+o to expand".
  expandHint: string;
}

export function isViewMode(value: unknown): value is ViewMode {
  return typeof value === "string" && (VIEW_MODES as readonly string[]).includes(value);
}

export function parseMode(value: unknown): ViewMode | undefined {
  if (typeof value !== "string") return undefined;
  const name = value.trim().toLowerCase();
  return isViewMode(name) ? name : undefined;
}

export function nextMode(mode: ViewMode): ViewMode {
  return VIEW_MODES[(VIEW_MODES.indexOf(mode) + 1) % VIEW_MODES.length];
}

export function isSubagentTool(tool: string): boolean {
  return tool === "subagent";
}

// The thinking block: hidden in quiet, its level in work, the full text in full.
export function thinkingLabel(level: string): string {
  return `${THINKING_MARK} Thinking level: ${level}`;
}

export function thinkingMarkdown(mode: ViewMode, markdown: string, level: string): string {
  // Quiet hides thinking. Work and full show the text when ctrl+t opens it; collapsed, it is the one-line
  // thinking-line.ts row (patch-pi thinking-label).
  if (mode === "quiet") return "";
  return markdown;
}

// Label for thinking that Pi hides with ctrl+t. Undefined restores Pi's default label.
export function hiddenThinkingLabel(mode: ViewMode, level: string): string | undefined {
  if (mode === "quiet" || mode === "work") return "";
  return undefined;
}

// The user prompt gets its glyph on the first line. Later lines are indented to line up under the text.
export function promptMarkdown(markdown: string): string {
  return markdown
    .split("\n")
    .map((line, i) => (i === 0 ? `${PROMPT_MARK} ${line}` : `${RESULT_INDENT}${line}`))
    .join("\n");
}

// A 24-bit foreground colour for a #rrggbb value. The colour is reset after the text.
export function hexSgr(hex: string, value: string): string {
  const n = Number.parseInt(hex.slice(1), 16);
  return `\x1b[38;2;${(n >> 16) & 255};${(n >> 8) & 255};${n & 255}m${value}\x1b[39m`;
}

const seg = (text: string, tone?: Tone, bold?: boolean): Seg => ({
  text,
  ...(tone ? { tone } : {}),
  ...(bold ? { bold } : {}),
});

const text = (value: unknown): string | undefined => (typeof value === "string" ? value : undefined);

// Drops trailing blank lines only. Blank lines in the middle of a result are kept.
function trimEnd(rows: string[]): string[] {
  let end = rows.length;
  while (end > 0 && rows[end - 1].trim() === "") end--;
  return rows.slice(0, end);
}

// While a call runs: the spinner frame and the time since it started.
export interface Live {
  frame: number;
  elapsedMs: number;
}
// What is known about a call besides its arguments: how it ended, how long it took, the edit's line counts, and
// the working directory (paths under it are shown relative).
export type Outcome = "interrupted" | "timeout";
export interface CallExtra {
  outcome?: Outcome;
  durationMs?: number;
  diffStat?: { added: number; removed: number };
  cwd?: string;
  // The model is still sending the arguments (write's content streams in).
  streaming?: boolean;
  // Time since the call row first showed (write while it streams).
  elapsedMs?: number;
  // Its arguments are complete but it has not started: Pi runs a message's calls only after the model has sent
  // all of them, so it waits for the calls after it to finish streaming.
  queued?: boolean;
  // ctrl+o state, for the write body in full mode.
  expanded?: boolean;
  expandHint?: string;
  // Syntax highlighting for a file body: painted lines (Pi's highlightCode). Plain lines without it.
  highlight?: (code: string, path: string) => string[];
}
export const SPINNER = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
// The running line and finished durations show from this age on, so quick calls stay quiet.
export const LIVE_ELAPSED_FROM_MS = 1000;
export const TIMEOUT_BAR_CELLS = 10;
export const INTERRUPT_HINT = "esc to interrupt";

export function formatElapsed(ms: number): string {
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m${String(s % 60).padStart(2, "0")}s`;
}

// Finished durations: one decimal under a minute (4.4s), then minutes and seconds.
export function formatDuration(ms: number): string {
  return ms < 60_000 ? `${(ms / 1000).toFixed(1)}s` : formatElapsed(ms);
}

// The glyph of a call: a spinner while it runs, green when done, red on error or timeout, yellow when interrupted,
// indigo for subagent calls. Without a live clock the running glyph pulses between dim and muted.
export function glyphSeg(state: CallState, tool: string, pulse = false, live?: Live, outcome?: Outcome): Seg {
  if (outcome === "interrupted") return seg(CALL_MARK, "warning");
  if (state === "error" || outcome === "timeout") return seg(CALL_MARK, "error");
  if (isSubagentTool(tool)) return { text: CALL_MARK, hex: SUBAGENT_HEX };
  if (state === "running" && live) return seg(SPINNER[live.frame % SPINNER.length], "accent");
  if (state === "running") return seg(CALL_MARK, pulse ? "muted" : "dim");
  return seg(CALL_MARK, "success");
}

// key=value pairs in the order the model sent them. Values are JSON, so strings are quoted and newlines escaped.
export function argPairs(tool: string, args: ToolArgs): Array<[string, string]> {
  const hidden = BODY_ARGS[tool] ?? [];
  const out: Array<[string, string]> = [];
  for (const [key, value] of Object.entries(args)) {
    if (hidden.includes(key)) continue;
    const json = JSON.stringify(value);
    if (json !== undefined) out.push([key, json]);
  }
  return out;
}

// A path relative to the working directory when it is inside it. Slashes and case are compared loosely (Windows).
export function shortPath(path: string, cwd?: string): string {
  if (!cwd) return path;
  const norm = (p: string) => p.replace(/\\/g, "/").replace(/\/+$/, "");
  const p = norm(path);
  const base = norm(cwd);
  if (p.toLowerCase().startsWith(`${base.toLowerCase()}/`)) return p.slice(base.length + 1);
  return path;
}

const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) ? v : undefined);

// The short summary after the tool name, per tool. Undefined means "no short form": show key=value pairs.
function summary(tool: string, args: ToolArgs, extra: CallExtra): Row | undefined {
  const path = text(args.path) ?? text(args.file_path);
  switch (tool) {
    case "bash": {
      const command = text(args.command);
      if (command === undefined) return undefined;
      const lines = command.split("\n");
      const row: Row = [seg("  $ ", "accent"), ...highlightShell(lines[0]).map((t) => seg(t.text, t.tone))];
      if (lines.length > 1) row.push(seg(` (+${lines.length - 1} lines)`, "muted"));
      return row;
    }
    case "read": {
      if (path === undefined) return undefined;
      const row: Row = [seg(`  ${shortPath(path, extra.cwd)}`, "toolOutput")];
      const offset = num(args.offset);
      const limit = num(args.limit);
      if (offset !== undefined || limit !== undefined) {
        const from = offset ?? 1;
        row.push(seg(limit !== undefined ? `:${from}-${from + limit - 1}` : `:${from}-`, "dim"));
      }
      return row;
    }
    case "edit":
    case "write": {
      if (path === undefined) return undefined;
      const row: Row = [seg(`  ${shortPath(path, extra.cwd)}`, "toolOutput")];
      if (extra.diffStat) row.push(seg(`  +${extra.diffStat.added}`, "toolDiffAdded"), seg(` -${extra.diffStat.removed}`, "toolDiffRemoved"));
      else if (tool === "write" && extra.streaming) {
        const content = text(args.content) ?? "";
        row.push(seg(`  writing… ${content.split("\n").length} lines`, "accent"), seg(` · ${fmtBytes(Buffer.byteLength(content))}`, "dim"));
        if (extra.elapsedMs !== undefined && extra.elapsedMs >= LIVE_ELAPSED_FROM_MS) row.push(seg(` · ${formatElapsed(extra.elapsedMs)}`, "dim"));
      }
      else if (tool === "write" && text(args.content) !== undefined) row.push(seg(`  ${text(args.content)!.split("\n").length} lines`, "dim"));
      return row;
    }
    case "grep":
    case "find": {
      const pattern = text(args.pattern);
      if (pattern === undefined) return undefined;
      const row: Row = [seg(`  ${JSON.stringify(pattern)}`, "syntaxString")];
      if (path !== undefined) row.push(seg(` in ${shortPath(path, extra.cwd)}`, "dim"));
      const glob = text(args.glob);
      if (glob !== undefined) row.push(seg(` (${glob})`, "dim"));
      return row;
    }
    case "ls":
      return [seg(`  ${path === undefined ? "." : shortPath(path, extra.cwd)}`, "toolOutput")];
    case "todo": {
      const action = text(args.action) ?? "?";
      const row: Row = [seg(`  ${action}`, "toolOutput")];
      if (Array.isArray(args.items)) row.push(seg(` ${args.items.length} items`, "dim"));
      if (num(args.id) !== undefined) row.push(seg(` #${args.id}`, "accent"));
      if (text(args.status)) row.push(seg(` → ${text(args.status)!.replace("_", " ")}`, "dim"));
      if (text(args.text)) row.push(seg(` ${JSON.stringify(text(args.text))}`, "syntaxString"));
      return row;
    }
    default:
      return undefined;
  }
}

// The header of a call: glyph, bold name, then the tool's short summary (or every argument as key=value), then how
// it ended: "interrupted after 2m13s" in yellow, "timed out after 3m00s" in red, or the duration when it took 1s+.
export function headerRow(tool: string, args: ToolArgs, state: CallState, pulse = false, live?: Live, extra: CallExtra = {}): Row {
  const glyph = extra.queued ? seg("○", "dim") : glyphSeg(state, tool, pulse, live, extra.outcome);
  const row: Row = [glyph, seg(` ${tool}`, "toolTitle", true)];
  const short = summary(tool, args, extra);
  if (short) row.push(...short);
  else for (const [key, value] of argPairs(tool, args)) row.push(seg(` ${key}=${value}`, "muted"));
  if (extra.queued) row.push(seg("  queued", "dim"));
  if (state !== "running" && extra.durationMs !== undefined) {
    const d = extra.durationMs;
    if (extra.outcome === "interrupted") row.push(seg(`  interrupted after ${formatElapsed(d)}`, "warning"));
    else if (extra.outcome === "timeout") row.push(seg(`  timed out after ${formatElapsed(d)}`, "error"));
    else if (d >= LIVE_ELAPSED_FROM_MS) row.push(seg(`  ${formatDuration(d)}`, "dim"));
  }
  return row;
}

// The second line of a running call, from 1s on: "running 12s / 9m40s ▰▱▱▱▱▱▱▱▱▱  · esc to interrupt".
// The budget and its bar show only when the call has a timeout (bash's `timeout`, in seconds).
export function runningRow(args: ToolArgs, live: Live): Row | undefined {
  if (live.elapsedMs < LIVE_ELAPSED_FROM_MS) return undefined;
  const row: Row = [seg(`${RESULT_INDENT}running ${formatElapsed(live.elapsedMs)}`, "accent")];
  const timeout = num(args.timeout);
  if (timeout !== undefined && timeout > 0) {
    const filled = Math.min(TIMEOUT_BAR_CELLS, Math.max(1, Math.ceil((live.elapsedMs / (timeout * 1000)) * TIMEOUT_BAR_CELLS)));
    row.push(seg(` / ${formatElapsed(timeout * 1000)} `, "dim"), seg("▰".repeat(filled), "accent"), seg("▱".repeat(TIMEOUT_BAR_CELLS - filled), "dim"));
  }
  row.push(seg(`  · ${INTERRUPT_HINT}`, "dim"));
  return row;
}

// Full mode, under the header: the content of write, the rest of a multi-line bash command. Edit shows its diff in
// the result (diff-view.ts).
function detailRows(tool: string, args: ToolArgs, extra: CallExtra = {}): Row[] {
  switch (tool) {
    case "write": {
      // While it streams, the header's counter is enough: the body would grow line by line over the screen.
      // While it streams: the last WRITE_TAIL_LINES lines (callRows adds them in every mode).
      if (extra.streaming) return [];
      const content = text(args.content) ?? "";
      if (content === "") return [];
      const path = text(args.path) ?? text(args.file_path) ?? "";
      const lines = extra.highlight ? extra.highlight(content, path) : content.split("\n");
      const cap = extra.expanded ? WORK_EXPANDED_LINES : WRITE_PREVIEW_LINES;
      // Highlighted lines carry their own colours, so their segment has no tone.
      const rows: Row[] = lines.slice(0, cap).map((line) => [extra.highlight ? seg(`${RESULT_INDENT}${line}`) : seg(`${RESULT_INDENT}${line}`, "toolOutput")]);
      const more = lines.length - Math.min(cap, lines.length);
      if (more > 0) rows.push(hiddenRow(more, extra.expanded ? "" : (extra.expandHint ?? "")));
      return rows;
    }
    case "bash": {
      const lines = (text(args.command) ?? "").split("\n");
      return lines.slice(1).map((line) => [seg(`${RESULT_INDENT}  `), ...highlightShell(line).map((t) => seg(t.text, t.tone))]);
    }
    default:
      return [];
  }
}

// Rows for a tool call (renderCall). Quiet hides calls; work shows the header and, while it runs, the running line;
// full adds the detail under it.
export function callRows(
  mode: ViewMode,
  tool: string,
  args: ToolArgs,
  state: CallState = "running",
  pulse = false,
  live?: Live,
  extra: CallExtra = {},
): Row[] {
  if (mode === "quiet") return [];
  const rows: Row[] = [headerRow(tool, args, state, pulse, live, extra)];
  if (state === "running" && live && !isSubagentTool(tool) && !extra.streaming) {
    const running = runningRow(args, live);
    if (running) rows.push(running);
  }
  if (extra.streaming && tool === "write") return [...rows, ...writeTailRows(args, extra)];
  return mode === "full" ? [...rows, ...detailRows(tool, args, extra)] : rows;
}

// While write streams: its last lines, numbered, with a cursor on the line being written.
export const WRITE_TAIL_LINES = 4;
export function fmtBytes(n: number): string {
  return n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`;
}
export function writeTailRows(args: ToolArgs, extra: CallExtra): Row[] {
  const content = text(args.content) ?? "";
  if (content === "") return [];
  const all = content.split("\n");
  const from = Math.max(0, all.length - WRITE_TAIL_LINES);
  const path = text(args.path) ?? text(args.file_path) ?? "";
  // Highlight only the tail (with a few lines before it for context), not the whole file on every delta.
  const ctx = Math.max(0, from - 8);
  const painted = extra.highlight ? extra.highlight(all.slice(ctx).join("\n"), path).slice(from - ctx) : all.slice(from);
  const width = String(all.length).length;
  return painted.map((line, i) => {
    const n = from + i + 1;
    return [
      seg(`${RESULT_INDENT}${n === all.length ? "▍" : " "}`, "accent"),
      seg(`${String(n).padStart(width)}  `, "dim"),
      extra.highlight ? seg(line) : seg(line, "toolOutput"),
    ];
  });
}

// "┄ 32 lines hidden · ctrl+o to expand ┄"
export function hiddenRow(count: number, hint: string): Row {
  return [seg(`${RESULT_INDENT}┄ ${count} lines hidden${hint ? ` · ${hint}` : ""} ┄`, "muted")];
}

// The last lines of streamed output while a call runs (no gutter), so a running command shows it is alive.
export const LIVE_TAIL_LINES = 3;
export function liveTailRows(output: string): Row[] {
  const lines = output.split("\n").filter((l) => l.trim() !== "");
  return lines.slice(-LIVE_TAIL_LINES).map((line) => [seg(`${RESULT_INDENT}${line}`, "dim")]);
}

// How a finished call ended, from its error text. Pi's bash reports "Command aborted" and "Command timed out".
export function outcomeOf(isError: boolean, output: string): Outcome | undefined {
  if (!isError) return undefined;
  if (/Command timed out after/i.test(output)) return "timeout";
  if (/Command aborted|^aborted$|Operation aborted/im.test(output)) return "interrupted";
  return undefined;
}


// Body lines, indented, with the mode's cap. Work truncates with an expand hint. Full never truncates.
function bodyRows(body: string[], toneOf: (line: string) => Tone, mode: ViewMode, options: ResultOptions): Row[] {
  const row = (line: string): Row => [seg(`${RESULT_INDENT}${line}`, toneOf(line))];
  if (options.expanded) {
    const rows = body.slice(0, WORK_EXPANDED_LINES).map(row);
    const hidden = body.length - rows.length;
    if (hidden > 0) rows.push([seg(`${RESULT_INDENT}┄ ${hidden} more lines (output capped at ${WORK_EXPANDED_LINES}) ┄`, "muted")]);
    return rows;
  }
  const [head, tail] = mode === "full" ? [FULL_HEAD_LINES, FULL_TAIL_LINES] : [WORK_HEAD_LINES, WORK_TAIL_LINES];
  // Hiding one line saves nothing: show everything up to head + tail + 1.
  if (body.length <= head + tail + 1) return body.map(row);
  return [...body.slice(0, head).map(row), hiddenRow(body.length - head - tail, options.expandHint), ...body.slice(-tail).map(row)];
}

// A failed call: a red ✗ line. Quiet hides it; work and full show the body under it, capped as above.
function errorRows(mode: ViewMode, _tool: string, output: string, options: ResultOptions): Row[] {
  const body = trimEnd(output.split("\n"));
  if (body.length === 0) return [[seg(`${ERROR_MARK} tool failed`, "error", true)]];
  const [first = "", ...rest] = body;
  return [[seg(`${ERROR_MARK} ${first}`, "error", true)], ...bodyRows(rest, () => "error", mode, options)];
}

// Rows for a finished tool result (renderResult). Quiet hides all tool results.
// An image read shows nothing more in work, because its call header already names the image.
export function resultRows(mode: ViewMode, tool: string, result: ToolResultInput, options: ResultOptions): Row[] {
  if (mode === "quiet") return [];
  if (result.isError) return errorRows(mode, tool, result.text, options);
  if (result.image && tool === "read" && mode === "work") return [];
  // A read is its header line (path and range): the model needed the content, the user rarely does. ctrl+o shows it.
  if (tool === "read" && !options.expanded) return [];
  const body = trimEnd(result.text.split("\n"));
  if (body.length === 0) return [];
  return bodyRows(body, () => "dim", mode, options);
}
