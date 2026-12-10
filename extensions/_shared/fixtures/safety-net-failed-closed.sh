cd ~/Projetos/spidair; python3 - <<'EOF'
import io
p="extensions/view-mode/modes.ts"; s=io.open(p,encoding="utf8",newline="").read()
s=s.replace('export type Tone = "dim" | "muted" |','export type Tone = "dim" | "muted" | "accent" |')
s=s.replace('''export function glyphSeg(state: CallState, tool: string, pulse = false): Seg {
  if (state === "error") return seg(CALL_MARK, "error");
  if (isSubagentTool(tool)) return { text: CALL_MARK, hex: SUBAGENT_HEX };
  if (state === "running") return seg(CALL_MARK, pulse ? "muted" : "dim");''','''// A running call, while it runs: the spinner frame and the time since it started.
export interface Live {
  frame: number;
  elapsedMs: number;
}
export const SPINNER = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
// The elapsed time shows from this age on, so quick calls do not flash a counter.
export const LIVE_ELAPSED_FROM_MS = 1000;

export function formatElapsed(ms: number): string {
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  return `${m}m${String(s % 60).padStart(2, "0")}s`;
}

export function glyphSeg(state: CallState, tool: string, pulse = false, live?: Live): Seg {
  if (state === "error") return seg(CALL_MARK, "error");
  if (isSubagentTool(tool)) return { text: CALL_MARK, hex: SUBAGENT_HEX };
  if (state === "running" && live) return seg(SPINNER[live.frame % SPINNER.length], "accent");
  if (state === "running") return seg(CALL_MARK, pulse ? "muted" : "dim");''')
s=s.replace('''export function headerRow(tool: string, args: ToolArgs, state: CallState, pulse = false): Row {
  const row: Row = [glyphSeg(state, tool, pulse), seg(` ${tool}`, "toolTitle", true)];
  for (const [key, value] of argPairs(tool, args)) row.push(seg(` ${key}=${value}`, "muted"));
  return row;
}''','''// Bash shows its command as a shell line ($ cmd) in the output colour, not as escaped JSON. A multi-line command
// shows its first line and how many more there are; full mode keeps all of it under the header.
export function headerRow(tool: string, args: ToolArgs, state: CallState, pulse = false, live?: Live): Row {
  const row: Row = [glyphSeg(state, tool, pulse, live), seg(` ${tool}`, "toolTitle", true)];
  const command = tool === "bash" ? text(args.command) : undefined;
  if (command !== undefined) {
    const lines = command.split("\\n");
    row.push(seg("  $ ", "accent"), seg(lines[0], "toolOutput"));
    if (lines.length > 1) row.push(seg(` (+${lines.length - 1} lines)`, "muted"));
  }
  for (const [key, value] of argPairs(tool, args)) {
    if (command !== undefined && key === "command") continue;
    row.push(seg(` ${key}=${value}`, "muted"));
  }
  if (state === "running" && live && live.elapsedMs >= LIVE_ELAPSED_FROM_MS) row.push(seg(`  running ${formatElapsed(live.elapsedMs)}`, "accent"));
  return row;
}''')
s=s.replace('''    default:
      return [];
  }
}

// Rows for a tool call''','''    case "bash": {
      const lines = (text(args.command) ?? "").split("\\n");
      return lines.length > 1 ? lines.slice(1).map((line) => [seg(`${RESULT_INDENT}  ${line}`, "toolOutput")]) : [];
    }
    default:
      return [];
  }
}

// Rows for a tool call''')
s=s.replace('''export function callRows(mode: ViewMode, tool: string, args: ToolArgs, state: CallState = "running", pulse = false): Row[] {
  if (mode === "quiet") return [];
  const head = headerRow(tool, args, state, pulse);''','''export function callRows(mode: ViewMode, tool: string, args: ToolArgs, state: CallState = "running", pulse = false, live?: Live): Row[] {
  if (mode === "quiet") return [];
  const head = headerRow(tool, args, state, pulse, live);''')
io.open(p,"w",encoding="utf8",newline="").write(s)
EOF
grep -n "^function text\|const text = \|function text(" extensions/view-mode/modes.ts