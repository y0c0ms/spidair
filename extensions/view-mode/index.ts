// View mode: one switch for how much of the transcript the user sees. Modes and their rules live in modes.ts.
// Pi APIs used (node_modules/@earendil-works/pi-coding-agent/docs/):
//   pi.registerToolRenderer(resolver) (extensions.md, "pi.registerToolRenderer(resolver)"): renderers for any tool
//     name, built-in or not. The renderer shell is self, so Pi's boxed fill is not drawn. Execution is not replaced.
//   pi.registerMarkdownTransformer(transformer, { messageTypes }) (extensions.md, "pi.registerMarkdownTransformer"):
//     display only. One transformer adds the prompt glyph to user text and turns thinking into its level line.
//   ctx.ui.setHiddenThinkingLabel (extensions.md, "ctx.ui"): label for thinking that ctrl+t hides.
//   ctx.ui.getToolsExpanded / setToolsExpanded (extensions.md, "ctx.ui"): ctrl+o state. Toggled twice to redraw rows.
//   pi.registerShortcut (extensions.md, "pi.registerShortcut(shortcut, options)"), pi.registerCommand,
//   pi.appendEntry (extensions.md, "pi.appendEntry(customType, data?)"), ctx.sessionManager.getBranch(),
//   session_start (extensions.md, "#### session_start"), pi.events (extensions.md, "pi.events").
import type { ExtensionAPI, ExtensionContext, Theme } from "@earendil-works/pi-coding-agent";
import { getLanguageFromPath, highlightCode } from "@earendil-works/pi-coding-agent";
import { Card, type CardPart, type CardTone } from "./card.ts";
import { Text, type Component } from "@earendil-works/pi-tui";
import { loadConfig } from "../_shared/config.ts";
import { registerSettingRows } from "../_shared/settings-page.ts";
import { subagentCallRows, subagentInfo, type SubagentInfo } from "./subagent-row.ts";
import { EditDiffView } from "./diff-view.ts";
import { diffStats, parseDisplayDiff } from "./diff.ts";
import { ThinkingClock, thinkingLines, type ThinkingIconMode, type ThinkingInfo } from "./thinking-line.ts";
import type { Seg } from "./modes.ts";
import {
  callRows,
  CARD_TOOLS,
  RESULT_INDENT,
  liveTailRows,
  outcomeOf,
  BLANK_ROW,
  type CallExtra,
  type Outcome,
  DEFAULT_VIEW_MODE,
  hexSgr,
  hiddenThinkingLabel,
  nextMode,
  parseMode,
  promptMarkdown,
  resultRows,
  thinkingMarkdown,
  VIEW_MODES,
  type CallState,
  type Row,
  type ToolArgs,
  type ViewMode,
} from "./modes.ts";

export const VIEW_CHANNEL = "spidair:view-mode";
export const VIEW_ENTRY = "view-mode";
// alt+v is Pi's paste-image key on Windows and WSL, so view mode uses ctrl+alt+v (not in Pi's or herdr's defaults).
export const VIEW_SHORTCUT = "ctrl+alt+v";

// Tool arguments are the model's JSON. A value that is not an object is read as no arguments, so the header shows the name only.
const asArgs = (value: unknown): ToolArgs => (typeof value === "object" && value !== null ? (value as ToolArgs) : {});

// What a tool row remembers between its call and its result, through context.state.
interface RowState {
  done?: boolean;
  isError?: boolean;
  pulse?: boolean;
  timer?: ReturnType<typeof setInterval>;
  // Spinner frame and start time while the call runs (modes.ts Live), then how it ended.
  frame?: number;
  startedAt?: number;
  durationMs?: number;
  outcome?: Outcome;
  diffStat?: { added: number; removed: number };
  // The subagent tool's launch state: its run id, async flag and progress (subagent-row.ts).
  subagent?: SubagentInfo;
  // While the arguments stream in (write's content): when the first chunk showed, and the spinner step.
  streamedAt?: number;
  streamFrame?: number;
}

// A running call spins its glyph and counts its time, one frame every PULSE_MS.
const PULSE_MS = 120;

const stateOf = (state: RowState): CallState => (!state.done ? "running" : state.isError ? "error" : "ok");

function startPulse(state: RowState, invalidate: () => void): void {
  state.startedAt ??= Date.now();
  state.frame ??= 0;
  state.timer = setInterval(() => {
    state.pulse = !state.pulse;
    state.frame = (state.frame ?? 0) + 1;
    invalidate();
  }, PULSE_MS);
  state.timer.unref();
}

function stopPulse(state: RowState): void {
  if (state.timer === undefined) return;
  clearInterval(state.timer);
  state.timer = undefined;
}

// One row of segments as a terminal line: each segment in its colour, then its background tint if it has one.
function paintLine(theme: Theme, row: readonly Seg[]): string {
  return row
    .map((seg) => {
      const colored = seg.hex ? hexSgr(seg.hex, seg.text) : seg.tone ? theme.fg(seg.tone, seg.text) : seg.text;
      const styled = seg.bold ? theme.bold(colored) : colored;
      return seg.bg ? theme.bg(seg.bg, styled) : styled;
    })
    .join("");
}

const EMPTY_COMPONENT: Component = {
  render: () => [],
  invalidate() {},
};

function paint(theme: Theme, rows: Row[], pad: number): Component {
  return new Text(rows.map((row) => paintLine(theme, row)).join("\n"), pad, 0);
}

// Inside a card the border is the indent, so a row's leading RESULT_INDENT goes.
function unindent(row: Row): Row {
  const [first, ...rest] = row;
  if (!first || !first.text.startsWith(RESULT_INDENT)) return row;
  return [{ ...first, text: first.text.slice(RESULT_INDENT.length) }, ...rest];
}

function cardTone(state: RowState): CardTone {
  if (state.outcome === "interrupted") return "warning";
  if (!state.done) return "accent";
  return state.isError || state.outcome === "timeout" ? "error" : "success";
}

function card(theme: Theme, part: CardPart, rows: Row[], state: RowState, pad: number): Component {
  const tone = cardTone(state);
  return new Card({
    part,
    lines: rows.map((row, i) => paintLine(theme, (part === "top" || part === "open") && i === 0 ? row : unindent(row))),
    pad,
    border: (s) => theme.fg(tone, s),
    blankBefore: part === "top" || part === "open",
  });
}

// Pi's code highlighter needs the theme set up; before that (tests, RPC) the body stays plain.
function highlight(code: string, path: string): string[] {
  try {
    return highlightCode(code, getLanguageFromPath(path));
  } catch {
    return code.split("\n");
  }
}

// The file an edit touched, from its arguments. Shown in the diff header.
function pathOf(args: ToolArgs): string {
  if (typeof args.path === "string") return args.path;
  if (typeof args.file_path === "string") return args.file_path;
  return "edit";
}

// Text of a tool result and, when the tool reports one, the diff from its details.
function resultOf(result: { content: Array<{ type: string; text?: string }>; details?: unknown }) {
  const text = result.content.map((part) => (part.type === "text" ? (part.text ?? "") : "")).join("\n");
  const details = result.details;
  const diff =
    typeof details === "object" && details !== null && "diff" in details && typeof details.diff === "string"
      ? details.diff
      : undefined;
  const image = result.content.some((part) => part.type === "image");
  return { text, diff, image };
}

export function configuredDefault(): ViewMode {
  const cfg = loadConfig("view-mode", { default: DEFAULT_VIEW_MODE });
  return parseMode(cfg.default) ?? DEFAULT_VIEW_MODE;
}

export interface ViewModeHandle {
  getMode(): ViewMode;
}

export function createViewMode(pi: ExtensionAPI): ViewModeHandle {
  let mode: ViewMode = DEFAULT_VIEW_MODE;

  // The hidden-thinking line, drawn every frame by patch-pi thinking-label: the animated web while thinking, the
  // gist after. Quiet drops it. Without the patch Pi uses the static label from hiddenThinkingLabel().
  const clock = new ThinkingClock();
  const doneLines = new Map<string, string[]>();
  // view-mode.thinkingIcon: "spin" (☸/⎈ swap, default) or "glow" (☸ pulsing).
  const iconCfg = loadConfig("view-mode", { thinkingIcon: "spin" }).thinkingIcon;
  const thinkingIcon: ThinkingIconMode = iconCfg === "glow" ? "glow" : "spin";
  (globalThis as { __spidairThinkingLabel?: unknown }).__spidairThinkingLabel = {
    hidden: () => mode === "quiet",
    line: (info: ThinkingInfo & { key: string }, width: number) => {
      const now = Date.now();
      const elapsed = clock.elapsed(info.key, info.active, now);
      if (info.active) return thinkingLines(info, width, now, elapsed, "ctrl+t", thinkingIcon);
      // A finished run never changes: cache it per key, width and text (the patch draws it on every frame).
      const k = `${info.key}|${width}|${info.thinking.length}`;
      let hit = doneLines.get(k);
      if (!hit) {
        hit = thinkingLines(info, width, now, elapsed, "ctrl+t", thinkingIcon);
        if (doneLines.size > 2000) doneLines.clear();
        doneLines.set(k, hit);
      }
      return hit;
    },
  };

  // Sets the mode, the thinking label and the tool rows. Does not persist or notify.
  const applyMode = (ctx: ExtensionContext, next: ViewMode) => {
    mode = next;
    ctx.ui.setHiddenThinkingLabel(hiddenThinkingLabel(mode, pi.getThinkingLevel()));
    // Toggling twice redraws the existing tool rows in the new mode and leaves ctrl+o as it was.
    const expanded = ctx.ui.getToolsExpanded();
    ctx.ui.setToolsExpanded(!expanded);
    ctx.ui.setToolsExpanded(expanded);
    pi.events.emit(VIEW_CHANNEL, { mode });
  };

  // The latest session context, for the settings page, which calls the change without one.
  let uiCtx: ExtensionContext | undefined;
  registerSettingRows("view-mode", () => [
    {
      id: "view.mode",
      group: "View",
      label: "View mode",
      kind: "choice",
      choices: VIEW_MODES,
      help: "quiet hides thinking and tool calls (final text only), work shows summaries, full shows everything. /view and ctrl+alt+v change it too.",
      value: () => mode,
      set: (v) => {
        if (uiCtx !== undefined) change(uiCtx, parseMode(String(v)) ?? mode);
      },
      save: { namespace: "view-mode", key: "default" },
    },
  ]);

  const change = (ctx: ExtensionContext, next: ViewMode) => {
    if (next === mode) return;
    applyMode(ctx, next);
    pi.appendEntry(VIEW_ENTRY, { mode });
    ctx.ui.notify(`View: ${mode}`, "info");
  };

  // Latest saved mode on the current branch. Entries from abandoned branches are not used.
  const restored = (ctx: ExtensionContext): ViewMode | undefined => {
    let found: ViewMode | undefined;
    for (const entry of ctx.sessionManager.getBranch()) {
      if (entry.type !== "custom" || entry.customType !== VIEW_ENTRY) continue;
      const data = entry.data;
      const saved = typeof data === "object" && data !== null && "mode" in data ? data.mode : undefined;
      found = parseMode(saved) ?? found;
    }
    return found;
  };

  pi.on("session_start", (_event, ctx) => {
    uiCtx = ctx;
    clock.clear();
    doneLines.clear();
    mode = restored(ctx) ?? configuredDefault();
    ctx.ui.setHiddenThinkingLabel(hiddenThinkingLabel(mode, pi.getThinkingLevel()));
    pi.events.emit(VIEW_CHANNEL, { mode });
  });

  // Every tool gets these rows, built-in or not. renderShell "self" drops Pi's boxed fill, so a row is plain text
  // indented by outputPad, the same indent as the prompt and the replies.
  pi.registerToolRenderer((toolName) => ({
    renderShell: "self",
    renderCall(args, theme, context) {
      const state = context.state as RowState;
      if (context.executionStarted && !state.done && state.timer === undefined) startPulse(state, () => context.invalidate());
      if (mode === "quiet") return EMPTY_COMPONENT;
      // A blank line before each call, so every block starts a line below the one before it.
      if (toolName === "subagent") return paint(theme, [BLANK_ROW, ...subagentCallRows(asArgs(args), stateOf(state), state.subagent, state.pulse === true, context.expanded === true)], context.outputPad);
      const streaming = context.argsComplete === false && !context.executionStarted;
      // While the arguments stream in, the spinner steps with each chunk (Pi redraws the row per delta), so a
      // stalled stream shows as a stopped spinner. The time counts from the first chunk.
      if (streaming) state.streamedAt ??= Date.now();
      const live =
        state.startedAt !== undefined
          ? { frame: state.frame ?? 0, elapsedMs: Date.now() - state.startedAt }
          : streaming && state.streamedAt !== undefined
            ? { frame: (state.streamFrame = (state.streamFrame ?? 0) + 1), elapsedMs: Date.now() - state.streamedAt }
            : undefined;
      const extra: CallExtra = {
        cwd: context.cwd,
        durationMs: state.durationMs,
        outcome: state.outcome,
        diffStat: state.diffStat,
        streaming,
        elapsedMs: live?.elapsedMs,
        queued: context.argsComplete === true && !context.executionStarted && !state.done,
        expanded: context.expanded,
        expandHint: context.keyHint("app.tools.expand", "to expand"),
        highlight,
      };
      const rows = callRows(mode, toolName, asArgs(args), stateOf(state), state.pulse === true, live, extra);
      if (CARD_TOOLS.has(toolName)) return card(theme, streaming ? "open" : "top", rows, state, context.outputPad);
      return paint(theme, [BLANK_ROW, ...rows], context.outputPad);
    },
    renderResult(result, { expanded }, theme, context) {
      const state = context.state as RowState;
      if (toolName === "subagent") state.subagent = subagentInfo(result, asArgs(context.args));
      // A partial result (streamed bash output) keeps the call running: spinner and timer go on, the tail shows.
      if (context.isPartial) {
        if (mode === "quiet") return EMPTY_COMPONENT;
        const tail = liveTailRows(resultOf(result).text);
        // Piped commands (| tail, | grep) print only at the end: say so instead of an empty row.
        const quiet = tail.length === 0 && state.startedAt !== undefined && Date.now() - state.startedAt > 1500;
        const live = tail.length > 0 ? tail : quiet ? [[{ text: "  (no output yet: piped output arrives at the end)", tone: "dim" as const }]] : [];
        if (CARD_TOOLS.has(toolName)) return card(theme, "side", live, state, context.outputPad);
        return paint(theme, live, context.outputPad);
      }
      if (!state.done) {
        // The call row's glyph depends on the result, so the call row is drawn again once the result is in.
        state.done = true;
        state.isError = context.isError;
        const finished = resultOf(result);
        if (state.startedAt !== undefined) state.durationMs = Date.now() - state.startedAt;
        state.outcome = outcomeOf(context.isError, finished.text);
        if (finished.diff !== undefined) state.diffStat = diffStats(parseDisplayDiff(finished.diff));
        stopPulse(state);
        // Deferred: Pi is inside its updateDisplay here, and a nested redraw adds the result component twice.
        setTimeout(() => context.invalidate(), 0);
      }
      if (mode === "quiet") return EMPTY_COMPONENT;
      const { text, diff, image } = resultOf(result);
      const expandHint = context.keyHint("app.tools.expand", "to expand");
      if (toolName === "edit" && !context.isError && diff !== undefined) {
        return new EditDiffView({
          path: pathOf(asArgs(context.args)),
          rows: parseDisplayDiff(diff),
          showBody: true,
          collapsed: mode === "work" && !expanded,
          expandHint,
          pad: context.outputPad,
          paint: (row) => paintLine(theme, row),
        });
      }
      const rows = resultRows(mode, toolName, { text, isError: context.isError, image }, { expanded, expandHint });
      if (CARD_TOOLS.has(toolName)) return card(theme, "bottom", rows, state, context.outputPad);
      return paint(theme, rows, context.outputPad);
    },
  }));

  // One transformer for both surfaces: the user prompt gets its glyph, thinking becomes its level line.
  pi.registerMarkdownTransformer(
    (markdown, context) =>
      context.messageType === "user" ? promptMarkdown(markdown) : thinkingMarkdown(mode, markdown, pi.getThinkingLevel()),
    { messageTypes: ["user", "assistant-thinking"] },
  );

  pi.registerShortcut(VIEW_SHORTCUT, {
    description: "Cycle view mode: quiet, work, full",
    handler: async (ctx) => change(ctx, nextMode(mode)),
  });

  pi.registerCommand("view", {
    description: "Set the view: /view quiet|work|full. No argument cycles to the next mode.",
    getArgumentCompletions: (prefix) => {
      const items = VIEW_MODES.filter((name) => name.startsWith(prefix.trim().toLowerCase())).map((name) => ({
        value: name,
        label: name,
      }));
      return items.length > 0 ? items : null;
    },
    handler: async (args, ctx) => {
      const raw = args.trim();
      if (!raw) return change(ctx, nextMode(mode));
      const next = parseMode(raw);
      if (!next) {
        ctx.ui.notify(`Unknown view "${raw}". Use quiet, work or full.`, "error");
        return;
      }
      change(ctx, next);
    },
  });

  return { getMode: () => mode };
}

export default function viewMode(pi: ExtensionAPI): void {
  createViewMode(pi);
}
