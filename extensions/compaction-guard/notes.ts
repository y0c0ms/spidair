// Compaction notes: what the assistant itself decided, so a compaction does not lose it. Deterministic, no model.
// Built from a session branch: the latest `todo` list (verbatim, from extensions/todo) and, per turn, the final assistant
// text plus the list items (bullets, numbered steps) the assistant wrote, newest turn first, deduped, capped at NOTES_LIMIT.
// The guard's own digest stores them inside the summary. A pi-vcc summary cannot carry them (vcc builds its result after
// the guard and drops sections it does not know), so index.ts stores them in a custom entry keyed by the compaction id
// and appends exactly that stored text to the summary message in the `context` hook.
import { listText, stateFromBranch } from "../todo/list.ts";

export const NOTES_HEADER = "[Assistant Notes]";
export const NOTES_LIMIT = 1500;
const TODO_LIMIT = 600;
const HEAD_LIMIT = 240;
const ITEM_LIMIT = 200;
const ITEMS_PER_TURN = 8;
const LIST_ITEM_RE = /^\s{0,6}(?:[-*•+]|\d{1,3}[.)])\s+(\S.*)$/;

type Entry = { type?: string; id?: string; message?: { role?: string; content?: unknown; stopReason?: string } };

function oneLine(text: string, limit: number): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > limit ? `${flat.slice(0, limit - 1)}…` : flat;
}

function assistantText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .map((p: { type?: string; text?: unknown }) => (p?.type === "text" && typeof p.text === "string" ? p.text : ""))
    .filter(Boolean)
    .join("\n");
}

/** The list items of a text, in order, one bounded line each. Lines inside fenced code blocks are skipped. */
export function listItems(text: string): string[] {
  const out: string[] = [];
  let fenced = false;
  for (const line of text.split("\n")) {
    if (/^\s*(```|~~~)/.test(line)) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const m = LIST_ITEM_RE.exec(line);
    if (m) {
      const item = oneLine(m[1].replace(/\*\*/g, ""), ITEM_LIMIT);
      if (item) out.push(item);
    }
  }
  return out;
}

/** The first prose of a text (list lines and code dropped), as one bounded line. */
function headLine(text: string): string {
  let fenced = false;
  const prose: string[] = [];
  for (const line of text.split("\n")) {
    if (/^\s*(```|~~~)/.test(line)) {
      fenced = !fenced;
      continue;
    }
    if (fenced || LIST_ITEM_RE.test(line)) continue;
    prose.push(line);
  }
  return oneLine(prose.join(" ").replace(/\*\*/g, ""), HEAD_LIMIT);
}

/** Per turn (a user message and what follows), the lines worth keeping: the final assistant text's head, then list items. */
function turnLines(entries: readonly Entry[]): Array<{ head: string; items: string[] }> {
  const turns: Array<{ head: string; items: string[] }> = [];
  let texts: string[] = [];
  const close = () => {
    if (texts.length === 0) return;
    const head = headLine(texts[texts.length - 1]);
    const items: string[] = [];
    // The final text's list first, then lists from earlier texts of the turn (plans stated mid-turn).
    const ordered = [texts[texts.length - 1], ...texts.slice(0, -1).reverse()];
    let n = 0;
    for (const t of ordered) {
      for (const item of listItems(t)) {
        if (n >= ITEMS_PER_TURN) break;
        items.push(item);
        n += 1;
      }
    }
    if (head || items.length > 0) turns.push({ head, items });
    texts = [];
  };
  for (const entry of entries) {
    if (entry.type !== "message" || !entry.message) continue;
    if (entry.message.role === "user") close();
    else if (entry.message.role === "assistant" && entry.message.stopReason !== "error" && entry.message.stopReason !== "aborted") {
      const text = assistantText(entry.message.content).trim();
      if (text) texts.push(text);
    }
  }
  close();
  return turns;
}

function todoBlock(entries: readonly unknown[]): string {
  const state = stateFromBranch(entries);
  if (state.items.length === 0) return "";
  const lines = listText(state).split("\n");
  const kept: string[] = [];
  let size = 0;
  for (const line of lines) {
    if (size + line.length + 1 > TODO_LIMIT) break;
    kept.push(line);
    size += line.length + 1;
  }
  if (kept.length < lines.length) kept.push(`(+${lines.length - kept.length} more items)`);
  return `Todo list (latest state):\n${kept.join("\n")}`;
}

/**
 * The notes for a compaction made at the end of `branch` (entries before the compaction entry). The todo list is its state
 * at the end of `branch`; the decisions come from the entries before `firstKeptEntryId` (the kept tail is still in context).
 * Pure: same input, same output. Empty string when there is nothing to note. Never longer than NOTES_LIMIT.
 */
export function buildNotes(branch: readonly unknown[], firstKeptEntryId?: string): string {
  const entries = branch as readonly Entry[];
  const keptIdx = firstKeptEntryId ? entries.findIndex((e) => e.id === firstKeptEntryId) : -1;
  const dropped = keptIdx >= 0 ? entries.slice(0, keptIdx) : entries;
  const parts = [NOTES_HEADER];
  const todo = todoBlock(branch);
  if (todo) parts.push(todo);
  const title = "Assistant decisions and conclusions, newest first:";
  let budget = NOTES_LIMIT - parts.join("\n").length - title.length - 2;
  const seen = new Set<string>();
  const kept: string[] = [];
  const turns = turnLines(dropped);
  outer: for (let t = turns.length - 1; t >= 0; t--) {
    const { head, items } = turns[t];
    const lines = [...(head ? [`- ${head}`] : []), ...items.map((item) => (head ? `  - ${item}` : `- ${item}`))];
    for (const rendered of lines) {
      const key = rendered.replace(/^\s*- /, "").toLowerCase();
      if (seen.has(key)) continue;
      if (rendered.length + 1 > budget) break outer;
      seen.add(key);
      kept.push(rendered);
      budget -= rendered.length + 1;
    }
  }
  if (kept.length > 0) parts.push(title, ...kept);
  return parts.length > 1 ? parts.join("\n") : "";
}
