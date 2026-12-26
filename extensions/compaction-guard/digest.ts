// The deterministic compaction summary: no model writes it (owner rule). It is built only from the messages being dropped
// and is bounded in size. It is the fallback of compaction-guard. A compaction package's own result replaces it.
import type { SessionBeforeCompactEvent } from "@earendil-works/pi-coding-agent";

export const DIGEST_LIMIT = 4000;
const LINE_LIMIT = 320;
const EARLIER_LIMIT = 600;
const CMD_LIMIT = 120;
const MAX_FILES = 15;

export type DroppedMessages = SessionBeforeCompactEvent["preparation"]["messagesToSummarize"];

function oneLine(text: string, limit = LINE_LIMIT): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > limit ? `${flat.slice(0, limit - 1)}…` : flat;
}

function userText(content: string | readonly { type: string }[]): string {
  if (typeof content === "string") return content;
  return content.map((part) => (part.type === "text" && "text" in part && typeof part.text === "string" ? part.text : "")).join(" ");
}

/**
 * Summary text for the messages a compaction drops. Pure: same input, same output.
 * The newest user requests are kept. When the text would pass DIGEST_LIMIT, the oldest are dropped and counted.
 */
function filePathOf(args: unknown): string | undefined {
  if (typeof args !== "object" || args === null) return undefined;
  const rec = args as Record<string, unknown>;
  for (const key of ["path", "file_path", "filePath"]) {
    if (typeof rec[key] === "string" && rec[key].trim() !== "") return rec[key].trim();
  }
  return undefined;
}

function commandOf(args: unknown): string | undefined {
  if (typeof args !== "object" || args === null) return undefined;
  const cmd = (args as Record<string, unknown>).command;
  return typeof cmd === "string" && cmd.trim() !== "" ? cmd.trim() : undefined;
}

function callLabel(name: string, args: unknown): string {
  const file = filePathOf(args);
  if (file) return `${name} ${file}`;
  const cmd = commandOf(args);
  return cmd ? `${name} "${oneLine(cmd, CMD_LIMIT)}"` : name;
}

/**
 * Summary text for the messages a compaction drops. Pure: same input, same output.
 * Keeps newest user requests, files touched (read vs edited/written), last shell command + outcome,
 * and tool counts. A tool call counts as done only when the messages hold its tool result (matched by toolCallId).
 * A call with no result (cancelled, e.g. when a user message interrupted the turn) is listed as cancelled and counts as nothing else.
 * When the text would pass DIGEST_LIMIT, the oldest requests are dropped and counted.
 * `notes` (notes.ts buildNotes, bounded by NOTES_LIMIT) is appended after a blank line, outside DIGEST_LIMIT.
 */
export function digestMessages(messages: DroppedMessages, previousSummary?: string, notes?: string): string {
  const answered = new Set<string>();
  for (const message of messages) if (message.role === "toolResult") answered.add(message.toolCallId);
  const requests: string[] = [];
  const tools = new Map<string, number>();
  const files = new Map<string, Set<string>>();
  const cancelled: string[] = [];
  let lastBash: { id: string; cmd: string; out?: string } | undefined;
  let results = 0;
  for (const message of messages) {
    if (message.role === "user") {
      const text = oneLine(userText(message.content));
      if (text) requests.push(text);
    } else if (message.role === "assistant") {
      for (const part of message.content) {
        if (part.type !== "toolCall") continue;
        if (!answered.has(part.id)) {
          cancelled.push(callLabel(part.name, part.arguments));
          continue;
        }
        tools.set(part.name, (tools.get(part.name) ?? 0) + 1);
        const file = filePathOf(part.arguments);
        if (file) {
          // Move to end so most recently touched files stay within MAX_FILES.
          const actions = files.get(file) ?? new Set<string>();
          actions.add(part.name);
          files.delete(file);
          files.set(file, actions);
        }
        if (part.name === "bash") {
          const cmd = commandOf(part.arguments);
          if (cmd) lastBash = { id: part.id, cmd };
        }
      }
    } else if (message.role === "toolResult") {
      results += 1;
      if (message.toolName === "bash" && lastBash?.id === message.toolCallId) {
        const out = oneLine(userText(message.content), CMD_LIMIT);
        if (out) lastBash.out = out;
      }
    }
  }
  const head = [
    `Compacted without a model: ${messages.length} earlier messages were dropped (${requests.length} user requests, ${results} tool results).`,
  ];
  if (previousSummary) head.push(`Earlier summary: ${oneLine(previousSummary, EARLIER_LIMIT)}`);
  const tail: string[] = [];
  if (files.size > 0) {
    const recent = [...files.entries()].slice(-MAX_FILES);
    tail.push(`Files touched: ${recent.map(([f, acts]) => `${f} (${[...acts].join(",")})`).join(", ")}.`);
  }
  if (cancelled.length > 0) {
    const shown = cancelled.slice(-MAX_FILES);
    const earlier = cancelled.length - shown.length;
    tail.push(`Cancelled with no result (not done): ${shown.join(", ")}${earlier > 0 ? ` (${earlier} earlier omitted)` : ""}.`);
  }
  if (lastBash) {
    const cmd = oneLine(lastBash.cmd, CMD_LIMIT);
    tail.push(lastBash.out ? `Last command: ${cmd} -> ${lastBash.out}` : `Last command: ${cmd}`);
  }
  if (tools.size > 0) {
    tail.push(`Tools used: ${[...tools].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1)).map(([name, n]) => `${name} x${n}`).join(", ")}.`);
  }
  // Room left for the request lines, with a placeholder for the count of dropped ones.
  const fixed = [...head, `User requests, oldest first (${requests.length} oldest omitted):`, ...tail].join("\n");
  let budget = DIGEST_LIMIT - fixed.length - 1;
  const kept: string[] = [];
  for (let i = requests.length - 1; i >= 0; i--) {
    const line = `- ${requests[i]}`;
    if (line.length + 1 > budget) break;
    budget -= line.length + 1;
    kept.unshift(line);
  }
  const omitted = requests.length - kept.length;
  const lines = [...head];
  if (requests.length > 0) {
    lines.push(`User requests, oldest first${omitted > 0 ? ` (${omitted} oldest omitted)` : ""}:`, ...kept);
  }
  lines.push(...tail);
  const text = lines.join("\n");
  return notes ? `${text}\n\n${notes}` : text;
}
